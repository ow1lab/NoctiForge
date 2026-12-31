use std::{future::Future, sync::Arc, task::Poll, time::Duration};

use artifact_core::{
    ArtifactPublication, ArtifactReadLimits, ArtifactRepository, ArtifactResolver, WorkLease,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use filesystem::{FilesystemRepository, LocalCleanup};
use tokio::sync::oneshot;

struct CompletionLease(Option<oneshot::Sender<()>>);

impl Drop for CompletionLease {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    ReadBlob,
    ReadManifest,
    WriteBlob,
    WriteManifest,
    CacheManifest,
}

#[allow(clippy::unwrap_used)]
async fn cancel_while_sqlite_is_locked(
    repository: Arc<dyn ArtifactRepository>,
    database: &std::path::Path,
    manifest: ArtifactManifest,
    operation: Operation,
) {
    // Real SQLite work cannot finish while this connection holds its exclusive
    // lock. Poll the public repository future once to enqueue its blocking job,
    // then abandon the waiter without releasing that lock.
    let connection = rusqlite::Connection::open(database).unwrap();
    connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let (sender, completed) = oneshot::channel();
    let lease: WorkLease = Arc::new(CompletionLease(Some(sender)));
    let retained = Arc::downgrade(&lease);
    let mut request = Box::pin(async move {
        let address = manifest.digest().unwrap();
        match operation {
            Operation::ReadBlob => {
                repository
                    .get_blob_leased(&manifest.main.digest, 4, lease)
                    .await
                    .unwrap();
            }
            Operation::ReadManifest => {
                repository
                    .get_manifest_leased(&address, ArtifactReadLimits::default(), lease)
                    .await
                    .unwrap();
            }
            Operation::WriteBlob => {
                let _ = repository
                    .put_blob_leased(b"new blob".as_slice().into(), lease)
                    .await
                    .unwrap();
            }
            Operation::WriteManifest => {
                let _ = repository
                    .put_manifest_leased(manifest, lease)
                    .await
                    .unwrap();
            }
            Operation::CacheManifest => {
                repository
                    .cache_manifest_leased(&address, manifest, lease)
                    .await
                    .unwrap();
            }
        }
    });
    std::future::poll_fn(|context| {
        assert!(matches!(request.as_mut().poll(context), Poll::Pending));
        Poll::Ready(())
    })
    .await;
    drop(request);
    assert!(
        retained.strong_count() > 0,
        "{operation:?} released its lease while SQLite work was outstanding"
    );
    connection.execute_batch("ROLLBACK").unwrap();
    drop(connection);
    tokio::time::timeout(Duration::from_secs(2), completed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retained.strong_count(), 0);
}

#[tokio::test]
async fn cancelled_sqlite_reads_and_writes_retain_leases_until_jobs_finish() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let (digest, size) = repository
        .put_blob(b"wasm".as_slice().into())
        .await
        .unwrap();
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest,
            size,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    let _ = repository.put_manifest(manifest.clone()).await.unwrap();
    let database = root.path().join("publication/artifacts.sqlite3");
    for operation in [
        Operation::ReadBlob,
        Operation::ReadManifest,
        Operation::WriteBlob,
        Operation::WriteManifest,
    ] {
        cancel_while_sqlite_is_locked(repository.clone(), &database, manifest.clone(), operation)
            .await;
    }
    // A resolver must propagate the same lease through local reads and cache writes.
    let resolver = Arc::new(ArtifactResolver::new(repository.clone(), None));
    for operation in [
        Operation::ReadBlob,
        Operation::ReadManifest,
        Operation::WriteBlob,
        Operation::WriteManifest,
        Operation::CacheManifest,
    ] {
        cancel_while_sqlite_is_locked(resolver.clone(), &database, manifest.clone(), operation)
            .await;
    }
    assert_eq!(
        repository.get_blob(&digest).await.unwrap().as_ref(),
        b"wasm"
    );
    assert_eq!(
        repository
            .get_manifest(&manifest.digest().unwrap())
            .await
            .unwrap(),
        manifest
    );
}

#[derive(Clone, Copy, Debug)]
enum BackgroundOperation {
    Publication,
    CacheWrite,
    Read,
}

#[tokio::test]
async fn cancelled_publication_cache_and_read_jobs_keep_cleanup_excluded() {
    for operation in [
        BackgroundOperation::Publication,
        BackgroundOperation::CacheWrite,
        BackgroundOperation::Read,
    ] {
        let root = tempfile::tempdir().unwrap();
        let repository = Arc::new(
            FilesystemRepository::new(root.path().to_path_buf())
                .await
                .unwrap(),
        );
        let (digest, size) = repository
            .put_blob(b"wasm".as_slice().into())
            .await
            .unwrap();
        let manifest = ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        };
        let _ = repository.put_manifest(manifest.clone()).await.unwrap();
        let database = root.path().join("publication/artifacts.sqlite3");
        let connection = rusqlite::Connection::open(database).unwrap();
        connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
        // Move the only repository owner into the request. After cancellation,
        // only its detached blocking job can keep cleanup excluded.
        let mut request = Box::pin(async move {
            match operation {
                BackgroundOperation::Publication => {
                    let _ = repository
                        .publish(
                            ArtifactPublication::new(
                                manifest.digest().unwrap(),
                                manifest,
                                b"wasm".as_slice().into(),
                            )
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                }
                BackgroundOperation::CacheWrite => {
                    let resolver = ArtifactResolver::new(repository, None);
                    let _ = resolver
                        .put_blob(b"cached".as_slice().into())
                        .await
                        .unwrap();
                }
                BackgroundOperation::Read => {
                    repository.get_blob(&digest).await.unwrap();
                }
            }
        });
        std::future::poll_fn(|context| {
            assert!(matches!(request.as_mut().poll(context), Poll::Pending));
            Poll::Ready(())
        })
        .await;
        drop(request);
        let cleanup = LocalCleanup::new(root.path().to_path_buf());
        assert_eq!(
            cleanup.clean(false).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "{operation:?} released repository ownership before its background job completed"
        );
        assert!(cleanup.clean(true).unwrap().files > 0);
        connection.execute_batch("ROLLBACK").unwrap();
        drop(connection);
        // Completion timing is controlled by SQLite, not a sleep. Retry only
        // while the completed worker is dropping its retained ownership.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match cleanup.clean(false) {
                    Ok(report) => break report,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => panic!("cleanup failed after {operation:?}: {error}"),
                }
            }
        })
        .await
        .unwrap();
        assert!(!root.path().join("publication").exists());
    }
}
