use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use artifact_core::{
    ArtifactError, ArtifactPublication, Digest, WorkLease, manifest::ArtifactManifest,
};
use bytes::Bytes;
use rusqlite::{Connection, TransactionBehavior, params};

use crate::{PUBLICATION_PATH, coordination::RepositoryLock};

const DATABASE_NAME: &str = "artifacts.sqlite3";

pub struct PublicationStore {
    path: PathBuf,
    repository_lock: Arc<RepositoryLock>,
}

impl PublicationStore {
    pub async fn initialize(&self) -> Result<(), ArtifactError> {
        self.write_leased(|_| Ok(()), None).await
    }

    pub async fn open(root: PathBuf) -> Result<Self, ArtifactError> {
        let path = root.join(PUBLICATION_PATH).join(DATABASE_NAME);
        let repository_lock = tokio::task::spawn_blocking(move || RepositoryLock::shared(&root))
            .await
            .map_err(storage_error)??;
        let store = Self {
            path,
            repository_lock: Arc::new(repository_lock),
        };
        // Read-only empty repositories need no database. Opening an existing one
        // forces hot-journal recovery before the repository becomes available.
        store.run_if_present(|_| Ok(())).await?;
        Ok(store)
    }

    pub async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError> {
        let path = self.path.clone();
        let repository_lock = self.repository_lock.clone();
        let digest = publication.digest();
        tokio::task::spawn_blocking(move || {
            let _repository_lock = repository_lock;
            let mut connection = connect(&path)?;
            if let Some(directory) = path.parent() {
                sync_directory_ancestors(directory)?;
            }
            write_publication(&mut connection, &publication, || Ok(()))
        })
        .await
        .map_err(|error| ArtifactError::PublicationOutcomeUnknown {
            digest,
            reason: error.to_string(),
        })?
    }

    pub async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        self.put_blob_leased(content, None).await
    }

    pub async fn put_blob_leased(
        &self,
        content: Bytes,
        lease: Option<WorkLease>,
    ) -> Result<(Digest, u64), ArtifactError> {
        let digest = Digest::new(&content);
        let size = u64::try_from(content.len()).map_err(storage_error)?;
        self.write_leased(
            move |transaction| insert_blob(transaction, digest, &content),
            lease,
        )
        .await?;
        Ok((digest, size))
    }

    pub async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        self.put_manifest_leased(manifest, None).await
    }

    pub async fn put_manifest_leased(
        &self,
        manifest: ArtifactManifest,
        lease: Option<WorkLease>,
    ) -> Result<Digest, ArtifactError> {
        manifest.validate()?;
        let content = serde_yaml::to_string(&manifest)?.into_bytes();
        let digest = Digest::new(&content);
        self.write_leased(
            move |transaction| insert_manifest(transaction, digest, manifest.main.digest, &content),
            lease,
        )
        .await?;
        Ok(digest)
    }

    #[cfg(test)]
    async fn write<F>(&self, operation: F) -> Result<(), ArtifactError>
    where
        F: FnOnce(&Connection) -> Result<(), ArtifactError> + Send + 'static,
    {
        self.write_leased(operation, None).await
    }

    async fn write_leased<F>(
        &self,
        operation: F,
        lease: Option<WorkLease>,
    ) -> Result<(), ArtifactError>
    where
        F: FnOnce(&Connection) -> Result<(), ArtifactError> + Send + 'static,
    {
        let path = self.path.clone();
        let repository_lock = self.repository_lock.clone();
        tokio::task::spawn_blocking(move || {
            let _repository_lock = repository_lock;
            let _lease = lease;
            let mut connection = connect(&path)?;
            if let Some(directory) = path.parent() {
                sync_directory_ancestors(directory)?;
            }
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            operation(&transaction)?;
            transaction.commit().map_err(storage_error)
        })
        .await
        .map_err(storage_error)?
    }

    pub async fn blob(&self, digest: Digest) -> Result<Option<Bytes>, ArtifactError> {
        self.run_if_present(move |connection| {
            read_content(
                &connection,
                "SELECT content FROM blobs WHERE digest = ?1",
                digest,
            )
            .map(|content| content.map(Bytes::from))
        })
        .await
        .map(Option::flatten)
    }

    pub async fn blob_bounded(
        &self,
        digest: Digest,
        max_bytes: usize,
    ) -> Result<Option<Bytes>, ArtifactError> {
        self.blob_leased(digest, max_bytes, None).await
    }

    pub async fn blob_leased(
        &self,
        digest: Digest,
        max_bytes: usize,
        lease: Option<WorkLease>,
    ) -> Result<Option<Bytes>, ArtifactError> {
        self.run_if_present_leased(
            move |connection| {
                read_content_bounded(
                    &connection,
                    "SELECT content FROM blobs WHERE digest = ?1",
                    digest,
                    max_bytes,
                    "stored artifact",
                )
                .map(|content| content.map(Bytes::from))
            },
            lease,
        )
        .await
        .map(Option::flatten)
    }

    pub async fn manifest_bounded(
        &self,
        digest: Digest,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, ArtifactError> {
        self.manifest_leased(digest, max_bytes, None).await
    }

    pub async fn manifest_leased(
        &self,
        digest: Digest,
        max_bytes: usize,
        lease: Option<WorkLease>,
    ) -> Result<Option<Vec<u8>>, ArtifactError> {
        self.run_if_present_leased(
            move |connection| read_manifest_bounded(&connection, digest, max_bytes),
            lease,
        )
        .await
        .map(Option::flatten)
    }

    pub async fn manifest(&self, digest: Digest) -> Result<Option<Vec<u8>>, ArtifactError> {
        self.run_if_present(move |connection| read_manifest(&connection, digest))
            .await
            .map(Option::flatten)
    }

    async fn run_if_present<T, F>(&self, operation: F) -> Result<Option<T>, ArtifactError>
    where
        T: Send + 'static,
        F: FnOnce(Connection) -> Result<T, ArtifactError> + Send + 'static,
    {
        self.run_if_present_leased(operation, None).await
    }

    async fn run_if_present_leased<T, F>(
        &self,
        operation: F,
        lease: Option<WorkLease>,
    ) -> Result<Option<T>, ArtifactError>
    where
        T: Send + 'static,
        F: FnOnce(Connection) -> Result<T, ArtifactError> + Send + 'static,
    {
        let path = self.path.clone();
        let repository_lock = self.repository_lock.clone();
        tokio::task::spawn_blocking(move || {
            let _repository_lock = repository_lock;
            let _lease = lease;
            if path.try_exists()? {
                operation(connect(&path)?).map(Some)
            } else {
                Ok(None)
            }
        })
        .await
        .map_err(storage_error)?
    }
}

fn connect(path: &Path) -> Result<Connection, ArtifactError> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let mut connection = Connection::open(path).map_err(storage_error)?;
    connection
        .busy_timeout(Duration::from_secs(30))
        .map_err(storage_error)?;
    // EXTRA also synchronizes the directory when the rollback journal is unlinked.
    // WAL would require coordinating its additional files with repository cleanup.
    connection
        .execute_batch(
            "PRAGMA journal_mode = DELETE;
             PRAGMA synchronous = EXTRA;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(storage_error)?;
    let initialized: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'blobs')
                AND EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'manifests')",
            [],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if !initialized {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        transaction
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS blobs (
                    digest TEXT PRIMARY KEY NOT NULL,
                    content BLOB NOT NULL
                );
                CREATE TABLE IF NOT EXISTS manifests (
                    digest TEXT PRIMARY KEY NOT NULL,
                    blob_digest TEXT NOT NULL REFERENCES blobs(digest),
                    content BLOB NOT NULL
                );",
            )
            .map_err(storage_error)?;
        transaction.commit().map_err(storage_error)?;
    }
    Ok(connection)
}

fn write_publication(
    connection: &mut Connection,
    publication: &ArtifactPublication,
    after_blob: impl FnOnce() -> Result<(), ArtifactError>,
) -> Result<Digest, ArtifactError> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let blob_digest = publication.manifest().main.digest;
    insert_blob(&transaction, blob_digest, publication.blob())?;
    after_blob()?;
    let digest = publication.digest();
    insert_manifest(
        &transaction,
        digest,
        blob_digest,
        publication.manifest_content(),
    )?;
    // A commit error does not prove that the durable commit point was missed.
    // Preserve the address so callers can safely confirm it with an idempotent retry.
    transaction
        .commit()
        .map_err(|error| ArtifactError::PublicationOutcomeUnknown {
            digest,
            reason: error.to_string(),
        })?;
    Ok(digest)
}

fn insert_blob(
    connection: &Connection,
    digest: Digest,
    content: &[u8],
) -> Result<(), ArtifactError> {
    match read_content(
        connection,
        "SELECT content FROM blobs WHERE digest = ?1",
        digest,
    )? {
        Some(existing) if existing != content => Err(storage_error("blob digest collision")),
        Some(_) => Ok(()),
        None => {
            connection
                .execute(
                    "INSERT INTO blobs (digest, content) VALUES (?1, ?2)",
                    params![digest.to_string(), content],
                )
                .map_err(storage_error)?;
            Ok(())
        }
    }
}

fn insert_manifest(
    connection: &Connection,
    digest: Digest,
    blob_digest: Digest,
    content: &[u8],
) -> Result<(), ArtifactError> {
    read_content(
        connection,
        "SELECT content FROM blobs WHERE digest = ?1",
        blob_digest,
    )?
    .ok_or(ArtifactError::NotFound(blob_digest))?;
    match read_manifest(connection, digest)? {
        Some(existing) if existing != content => Err(storage_error("manifest digest collision")),
        Some(_) => Ok(()),
        None => {
            connection
                .execute(
                    "INSERT INTO manifests (digest, blob_digest, content) VALUES (?1, ?2, ?3)",
                    params![digest.to_string(), blob_digest.to_string(), content],
                )
                .map_err(storage_error)?;
            Ok(())
        }
    }
}

fn read_manifest(
    connection: &Connection,
    digest: Digest,
) -> Result<Option<Vec<u8>>, ArtifactError> {
    read_manifest_bounded(connection, digest, usize::MAX)
}

fn read_manifest_bounded(
    connection: &Connection,
    digest: Digest,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, ArtifactError> {
    let mut statement = connection
        .prepare("SELECT blob_digest, content FROM manifests WHERE digest = ?1")
        .map_err(storage_error)?;
    let mut rows = statement
        .query([digest.to_string()])
        .map_err(storage_error)?;
    let Some(row) = rows.next().map_err(storage_error)? else {
        return Ok(None);
    };
    let value = row.get_ref(1).map_err(storage_error)?;
    let content = value.as_blob().map_err(storage_error)?;
    if content.len() > max_bytes {
        return Err(ArtifactError::ResourceExhausted("manifest"));
    }
    verify_content(digest, content)?;
    let manifest: ArtifactManifest = serde_yaml::from_slice(content)?;
    manifest.validate()?;
    let blob_digest: String = row.get(0).map_err(storage_error)?;
    if manifest.main.digest.to_string() != blob_digest {
        return Err(storage_error("manifest blob reference conflict"));
    }
    Ok(Some(content.to_vec()))
}

fn verify_content(digest: Digest, content: &[u8]) -> Result<(), ArtifactError> {
    let actual = Digest::new(content);
    if actual != digest {
        return Err(ArtifactError::DigestMismatch {
            expected: digest,
            actual,
        });
    }
    Ok(())
}

fn read_content(
    connection: &Connection,
    query: &str,
    digest: Digest,
) -> Result<Option<Vec<u8>>, ArtifactError> {
    read_content_bounded(connection, query, digest, usize::MAX, "stored artifact")
}

fn read_content_bounded(
    connection: &Connection,
    query: &str,
    digest: Digest,
    max_bytes: usize,
    resource: &'static str,
) -> Result<Option<Vec<u8>>, ArtifactError> {
    let mut statement = connection.prepare(query).map_err(storage_error)?;
    let mut rows = statement
        .query([digest.to_string()])
        .map_err(storage_error)?;
    let Some(row) = rows.next().map_err(storage_error)? else {
        return Ok(None);
    };
    // SQLite owns this borrowed value. Reject before allocating an application-owned copy.
    let value = row.get_ref(0).map_err(storage_error)?;
    let content = value.as_blob().map_err(storage_error)?;
    if content.len() > max_bytes {
        return Err(ArtifactError::ResourceExhausted(resource));
    }
    verify_content(digest, content)?;
    Ok(Some(content.to_vec()))
}

fn sync_directory_ancestors(directory: &Path) -> Result<(), ArtifactError> {
    // SQLite synchronizes its files and journal, not newly-created ancestor entries.
    // Sync bottom-up so even a newly-created repository root survives a power loss.
    for ancestor in fs::canonicalize(directory)?.ancestors() {
        File::open(ancestor)?.sync_all()?;
    }
    Ok(())
}

fn storage_error(error: impl std::fmt::Display) -> ArtifactError {
    ArtifactError::Storage(error.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{
        process::{Child, Command, Stdio},
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use artifact_core::{
        ArtifactRepository,
        manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
    };

    use super::*;
    use crate::FilesystemRepository;

    fn publication(blob: Bytes, media_type: &str) -> ArtifactPublication {
        let manifest = ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest: Digest::new(&blob),
                size: u64::try_from(blob.len()).unwrap(),
                media_type: media_type.to_owned(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        };
        ArtifactPublication::new(manifest.digest().unwrap(), manifest, blob).unwrap()
    }

    fn crash_publication() -> ArtifactPublication {
        // Exceed SQLite's default page cache so uncommitted pages reach the DB
        // and recovery really needs the hot rollback journal, not just memory.
        publication(Bytes::from(vec![42; 4 * 1024 * 1024]), "application/wasm")
    }

    #[tokio::test]
    async fn staged_blob_is_invisible_to_readers_and_rolls_back() {
        let directory = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        let publication = publication(Bytes::from_static(b"private staging"), "application/wasm");
        let staged = publication.clone();
        let path = directory.path().join(PUBLICATION_PATH).join(DATABASE_NAME);
        let (ready_sender, ready_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let writer = thread::spawn(move || {
            let mut connection = connect(&path).unwrap();
            write_publication(&mut connection, &staged, || {
                ready_sender.send(()).unwrap();
                release_receiver
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                Err(storage_error("injected failure after blob staging"))
            })
        });
        ready_receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert!(matches!(
            repository.get_manifest(&publication.digest()).await,
            Err(ArtifactError::NotFound(_))
        ));
        assert!(matches!(
            repository
                .get_blob(&publication.manifest().main.digest)
                .await,
            Err(ArtifactError::NotFound(_))
        ));
        assert!(
            !repository
                .exist_blob(&publication.manifest().main.digest)
                .await
                .unwrap()
        );
        release_sender.send(()).unwrap();
        assert!(matches!(
            writer.join().unwrap(),
            Err(ArtifactError::Storage(_))
        ));
        let reopened = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        assert!(
            !reopened
                .exist_blob(&publication.manifest().main.digest)
                .await
                .unwrap()
        );
        assert_eq!(
            reopened.publish(publication.clone()).await.unwrap(),
            publication.digest()
        );
    }

    // Launched only by the two crash tests below. The parent kills this process
    // after a marker, so neither Rust destructors nor SQLite close can run.
    #[test]
    fn crash_writer_subprocess() {
        let Some(root) = std::env::var_os("FILESYSTEM_PUBLICATION_CRASH_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let mode = std::env::var("FILESYSTEM_PUBLICATION_CRASH_MODE").unwrap();
        if mode.starts_with("cache-") {
            crash_cache_writer(&root, &mode);
            return;
        }
        let mut connection = connect(&root.join(PUBLICATION_PATH).join(DATABASE_NAME)).unwrap();
        sync_directory_ancestors(&root.join(PUBLICATION_PATH)).unwrap();
        let publication = crash_publication();
        if mode == "staged" {
            let _ = write_publication(&mut connection, &publication, || {
                mark_and_wait_for_kill(&root)
            });
        } else {
            assert_eq!(
                write_publication(&mut connection, &publication, || Ok(())).unwrap(),
                publication.digest()
            );
            mark_and_wait_for_kill(&root);
        }
    }

    fn crash_cache_manifest() -> ArtifactManifest {
        let mut manifest = crash_publication().manifest().clone();
        // Force uncommitted manifest pages to spill just like the blob crash test.
        manifest.main.media_type = "x".repeat(4 * 1024 * 1024);
        manifest
    }

    fn crash_cache_writer(root: &Path, mode: &str) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let store = runtime
            .block_on(PublicationStore::open(root.to_path_buf()))
            .unwrap();
        let publication = crash_publication();
        let manifest = crash_cache_manifest();
        let is_manifest = mode.contains("manifest");
        if is_manifest {
            let _ = runtime
                .block_on(store.put_blob(publication.blob().clone()))
                .unwrap();
        }
        if mode.ends_with("staged") {
            let root = root.to_path_buf();
            // Exercise the same transaction wrapper as independent cache puts,
            // stopping after insertion and before commit on its blocking worker.
            let _ = runtime.block_on(store.write(move |transaction| {
                if is_manifest {
                    let content = serde_yaml::to_string(&manifest).unwrap();
                    insert_manifest(
                        transaction,
                        manifest.digest().unwrap(),
                        manifest.main.digest,
                        content.as_bytes(),
                    )?;
                } else {
                    insert_blob(
                        transaction,
                        publication.manifest().main.digest,
                        publication.blob(),
                    )?;
                }
                mark_and_wait_for_kill(&root)
            }));
        } else {
            if is_manifest {
                let _ = runtime.block_on(store.put_manifest(manifest)).unwrap();
            } else {
                let _ = runtime
                    .block_on(store.put_blob(publication.blob().clone()))
                    .unwrap();
            }
            mark_and_wait_for_kill(root);
        }
    }

    fn mark_and_wait_for_kill(root: &Path) -> ! {
        fs::write(root.join("crash-ready"), b"ready").unwrap();
        loop {
            thread::park();
        }
    }

    fn kill_writer_at_marker(root: &Path, mode: &str) {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "publication::tests::crash_writer_subprocess",
                "--nocapture",
            ])
            .env("FILESYSTEM_PUBLICATION_CRASH_ROOT", root)
            .env("FILESYSTEM_PUBLICATION_CRASH_MODE", mode)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        wait_for_marker(root, &mut child);
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        if mode.ends_with("staged") {
            let journal = root
                .join(PUBLICATION_PATH)
                .join("artifacts.sqlite3-journal");
            let journal = fs::read(journal).unwrap();
            assert!(journal.len() > 512);
            assert!(journal.starts_with(&[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]));
            assert!(
                fs::metadata(root.join(PUBLICATION_PATH).join(DATABASE_NAME))
                    .unwrap()
                    .len()
                    > 1_000_000
            );
        }
    }

    fn wait_for_marker(root: &Path, child: &mut Child) {
        let started = Instant::now();
        while !root.join("crash-ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "crash helper exited before its marker"
            );
            if started.elapsed() > Duration::from_secs(20) {
                child.kill().unwrap();
                let _ = child.wait().unwrap();
                assert!(
                    started.elapsed() <= Duration::from_secs(20),
                    "crash helper did not reach its marker"
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[tokio::test]
    async fn process_crash_recovers_hot_journal_without_losing_existing_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        let existing = publication(
            Bytes::from_static(b"previously published"),
            "application/wasm",
        );
        assert_eq!(
            repository.publish(existing.clone()).await.unwrap(),
            existing.digest()
        );
        let cached = Bytes::from_static(b"independent cache must survive recovery");
        let (cached_digest, _) = repository.put_blob(cached.clone()).await.unwrap();
        drop(repository);

        kill_writer_at_marker(directory.path(), "staged");
        let reopened = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        let crashed = crash_publication();
        assert!(matches!(
            reopened.get_manifest(&crashed.digest()).await,
            Err(ArtifactError::NotFound(_))
        ));
        assert!(
            !reopened
                .exist_blob(&crashed.manifest().main.digest)
                .await
                .unwrap()
        );
        assert_eq!(
            reopened.get_manifest(&existing.digest()).await.unwrap(),
            *existing.manifest()
        );
        assert_eq!(
            reopened
                .get_blob(&existing.manifest().main.digest)
                .await
                .unwrap(),
            *existing.blob()
        );
        assert_eq!(reopened.get_blob(&cached_digest).await.unwrap(), cached);
        assert_eq!(
            reopened.publish(crashed.clone()).await.unwrap(),
            crashed.digest()
        );
        assert_eq!(
            reopened
                .get_blob(&crashed.manifest().main.digest)
                .await
                .unwrap(),
            *crashed.blob()
        );
    }

    #[tokio::test]
    async fn process_crash_after_commit_preserves_both_contents_and_allows_retry() {
        let directory = tempfile::tempdir().unwrap();
        kill_writer_at_marker(directory.path(), "committed");
        let reopened = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        let committed = crash_publication();
        assert_eq!(
            reopened.get_manifest(&committed.digest()).await.unwrap(),
            *committed.manifest()
        );
        assert_eq!(
            reopened
                .get_blob(&committed.manifest().main.digest)
                .await
                .unwrap(),
            *committed.blob()
        );
        assert_eq!(
            reopened.publish(committed.clone()).await.unwrap(),
            committed.digest()
        );
    }

    #[tokio::test]
    async fn cache_process_crashes_recover_atomic_writes_and_allow_retries() {
        for mode in [
            "cache-blob-staged",
            "cache-blob-committed",
            "cache-manifest-staged",
            "cache-manifest-committed",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let repository = FilesystemRepository::new(directory.path().to_path_buf())
                .await
                .unwrap();
            let existing = publication(
                Bytes::from_static(b"previous cache entry"),
                "application/wasm",
            );
            let _ = repository.publish(existing.clone()).await.unwrap();
            drop(repository);
            kill_writer_at_marker(directory.path(), mode);
            let reopened = FilesystemRepository::new(directory.path().to_path_buf())
                .await
                .unwrap();
            let publication = crash_publication();
            let manifest = crash_cache_manifest();
            let blob_digest = publication.manifest().main.digest;
            let digest = manifest.digest().unwrap();
            let committed = mode.ends_with("committed");
            let is_manifest = mode.contains("manifest");
            assert_eq!(
                reopened.exist_blob(&blob_digest).await.unwrap(),
                is_manifest || committed
            );
            if is_manifest && committed {
                assert_eq!(reopened.get_manifest(&digest).await.unwrap(), manifest);
            } else {
                assert!(matches!(
                    reopened.get_manifest(&digest).await,
                    Err(ArtifactError::NotFound(_))
                ));
            }
            assert_eq!(
                reopened
                    .get_blob(&existing.manifest().main.digest)
                    .await
                    .unwrap(),
                *existing.blob()
            );
            assert_eq!(
                reopened.get_manifest(&existing.digest()).await.unwrap(),
                *existing.manifest()
            );
            assert_eq!(
                reopened
                    .put_blob(publication.blob().clone())
                    .await
                    .unwrap()
                    .0,
                blob_digest
            );
            assert_eq!(
                reopened.put_manifest(manifest.clone()).await.unwrap(),
                digest
            );
            assert_eq!(
                reopened.get_blob(&blob_digest).await.unwrap(),
                *publication.blob()
            );
            assert_eq!(reopened.get_manifest(&digest).await.unwrap(), manifest);
        }
    }

    #[tokio::test]
    async fn retry_rejects_conflicting_stored_contents_without_overwriting_them() {
        let directory = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        let publication = publication(Bytes::from_static(b"collision checks"), "application/wasm");
        assert_eq!(
            repository.publish(publication.clone()).await.unwrap(),
            publication.digest()
        );
        let connection =
            connect(&directory.path().join(PUBLICATION_PATH).join(DATABASE_NAME)).unwrap();
        connection
            .execute(
                "UPDATE blobs SET content = ?1",
                [b"corrupt blob".as_slice()],
            )
            .unwrap();
        assert!(matches!(
            repository.publish(publication.clone()).await,
            Err(ArtifactError::DigestMismatch { .. })
        ));
        let content: Vec<u8> = connection
            .query_row("SELECT content FROM blobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(content, b"corrupt blob");
        connection
            .execute(
                "UPDATE blobs SET content = ?1",
                [publication.blob().as_ref()],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE manifests SET content = ?1",
                [b"corrupt manifest".as_slice()],
            )
            .unwrap();
        assert!(matches!(
            repository.publish(publication).await,
            Err(ArtifactError::DigestMismatch { .. })
        ));
        let content: Vec<u8> = connection
            .query_row("SELECT content FROM manifests", [], |row| row.get(0))
            .unwrap();
        assert_eq!(content, b"corrupt manifest");
    }
}
