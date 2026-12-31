use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactRepository, ArtifactResolver, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use async_trait::async_trait;
use bytes::Bytes;
use filesystem::{FilesystemRepository, LocalCleanup};

struct TrackedRepository {
    inner: FilesystemRepository,
    reads: AtomicUsize,
    writes: AtomicUsize,
    offline: AtomicBool,
    corrupt: AtomicBool,
}

impl TrackedRepository {
    fn read(&self) -> Result<(), ArtifactError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.offline.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("offline").into());
        }
        Ok(())
    }
}

#[async_trait]
impl ArtifactRepository for TrackedRepository {
    async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.publish(publication).await
    }

    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError> {
        self.read()?;
        if self.corrupt.load(Ordering::SeqCst) {
            return Ok(Bytes::from_static(b"wrong blob"));
        }
        self.inner.get_blob(digest).await
    }

    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        self.read()?;
        let mut manifest = self.inner.get_manifest(digest).await?;
        if self.corrupt.load(Ordering::SeqCst) {
            manifest.schema_version = 999;
        }
        Ok(manifest)
    }

    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError> {
        self.read()?;
        self.inner.exist_blob(digest).await
    }

    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.put_blob(content).await
    }

    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.put_manifest(manifest).await
    }
}

fn manifest(blob: Digest) -> ArtifactManifest {
    ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: blob,
            size: 6,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    }
}

async fn tracked(path: std::path::PathBuf) -> Result<Arc<TrackedRepository>, ArtifactError> {
    Ok(Arc::new(TrackedRepository {
        inner: FilesystemRepository::new(path).await?,
        reads: AtomicUsize::new(0),
        writes: AtomicUsize::new(0),
        offline: AtomicBool::new(false),
        corrupt: AtomicBool::new(false),
    }))
}

#[tokio::test]
async fn local_reads_and_writes_never_contact_remote() {
    let dir = tempfile::tempdir().unwrap();
    let local = tracked(dir.path().join("local")).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    remote.offline.store(true, Ordering::SeqCst);
    let resolver = ArtifactResolver::new(local.clone(), Some(remote.clone()));
    let content = Bytes::from_static(b"module");
    let (blob, size) = resolver.put_blob(content.clone()).await.unwrap();
    assert_eq!(size, 6);
    let digest = resolver.put_manifest(manifest(blob)).await.unwrap();
    assert_eq!(resolver.get_blob(&blob).await.unwrap(), content);
    assert_eq!(
        resolver.get_manifest(&digest).await.unwrap(),
        manifest(blob)
    );
    assert!(resolver.exist_blob(&blob).await.unwrap());
    assert_eq!(local.writes.load(Ordering::SeqCst), 2);
    assert_eq!(remote.reads.load(Ordering::SeqCst), 0);
    assert_eq!(remote.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn fallback_caches_manifests_and_blobs_for_offline_reads() {
    let dir = tempfile::tempdir().unwrap();
    let local = tracked(dir.path().join("local")).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    let content = Bytes::from_static(b"module");
    let (blob, _) = remote.inner.put_blob(content.clone()).await.unwrap();
    let digest = remote.inner.put_manifest(manifest(blob)).await.unwrap();
    let resolver = ArtifactResolver::new(local.clone(), Some(remote.clone()));
    assert!(resolver.exist_blob(&blob).await.unwrap());
    assert_eq!(
        resolver.get_manifest(&digest).await.unwrap(),
        manifest(blob)
    );
    assert_eq!(local.inner.get_blob(&blob).await.unwrap(), content);
    assert_eq!(
        local.inner.get_manifest(&digest).await.unwrap(),
        manifest(blob)
    );
    let reads = remote.reads.load(Ordering::SeqCst);
    remote.offline.store(true, Ordering::SeqCst);
    assert_eq!(
        resolver.get_manifest(&digest).await.unwrap(),
        manifest(blob)
    );
    assert_eq!(resolver.get_blob(&blob).await.unwrap(), content);
    assert_eq!(remote.reads.load(Ordering::SeqCst), reads);
    let reopened = tracked(dir.path().join("local")).await.unwrap();
    let offline = ArtifactResolver::new(reopened, None);
    assert_eq!(offline.get_manifest(&digest).await.unwrap(), manifest(blob));
    assert_eq!(offline.get_blob(&blob).await.unwrap(), content);
}

#[tokio::test]
async fn blob_fallback_is_cached_independently() {
    let dir = tempfile::tempdir().unwrap();
    let local = tracked(dir.path().join("local")).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    let content = Bytes::from_static(b"module");
    let (digest, _) = remote.inner.put_blob(content.clone()).await.unwrap();
    let resolver = ArtifactResolver::new(local.clone(), Some(remote.clone()));
    assert_eq!(resolver.get_blob(&digest).await.unwrap(), content);
    assert_eq!(local.inner.get_blob(&digest).await.unwrap(), content);
    remote.offline.store(true, Ordering::SeqCst);
    assert_eq!(resolver.get_blob(&digest).await.unwrap(), content);
    assert_eq!(remote.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn corrupt_downloads_are_rejected_before_caching() {
    let dir = tempfile::tempdir().unwrap();
    let local = tracked(dir.path().join("local")).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    let (blob, _) = remote
        .inner
        .put_blob(Bytes::from_static(b"module"))
        .await
        .unwrap();
    let digest = remote.inner.put_manifest(manifest(blob)).await.unwrap();
    remote.corrupt.store(true, Ordering::SeqCst);
    let resolver = ArtifactResolver::new(local.clone(), Some(remote));
    assert!(matches!(resolver.get_blob(&blob).await,
        Err(ArtifactError::DigestMismatch { expected, .. }) if expected == blob));
    assert!(matches!(resolver.get_manifest(&digest).await,
        Err(ArtifactError::DigestMismatch { expected, .. }) if expected == digest));
    assert_eq!(local.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn missing_artifacts_report_not_found_with_or_without_remote() {
    let dir = tempfile::tempdir().unwrap();
    let local = tracked(dir.path().join("local")).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    let digest = Digest::new(b"missing");
    let remote: Arc<dyn ArtifactRepository> = remote;
    for remote in [None, Some(remote)] {
        let resolver = ArtifactResolver::new(local.clone(), remote);
        assert!(matches!(resolver.get_blob(&digest).await,
            Err(ArtifactError::NotFound(d)) if d == digest));
        assert!(matches!(resolver.get_manifest(&digest).await,
            Err(ArtifactError::NotFound(d)) if d == digest));
        assert!(!resolver.exist_blob(&digest).await.unwrap());
    }
}

#[tokio::test]
async fn local_errors_do_not_trigger_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let local = tracked(dir.path().join("local")).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    local.offline.store(true, Ordering::SeqCst);
    let resolver = ArtifactResolver::new(local, Some(remote.clone()));
    let digest = Digest::new(b"anything");
    assert!(matches!(
        resolver.get_blob(&digest).await,
        Err(ArtifactError::Io(_))
    ));
    assert!(matches!(
        resolver.get_manifest(&digest).await,
        Err(ArtifactError::Io(_))
    ));
    assert!(matches!(
        resolver.exist_blob(&digest).await,
        Err(ArtifactError::Io(_))
    ));
    assert_eq!(remote.reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cleanup_is_local_only_and_remote_can_repopulate_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local");
    let local = tracked(path.clone()).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    let resolver = ArtifactResolver::new(local, Some(remote.clone()));
    let (blob, size) = resolver
        .put_blob(Bytes::from_static(b"module"))
        .await
        .unwrap();
    let digest = resolver.put_manifest(manifest(blob)).await.unwrap();
    assert_eq!(
        remote
            .inner
            .put_blob(resolver.get_blob(&blob).await.unwrap())
            .await
            .unwrap(),
        (blob, size)
    );
    assert_eq!(
        remote
            .inner
            .put_manifest(resolver.get_manifest(&digest).await.unwrap())
            .await
            .unwrap(),
        digest
    );
    drop(resolver);
    assert_eq!(
        LocalCleanup::new(path.clone()).clean(false).unwrap().files,
        1
    );
    assert_eq!(remote.reads.load(Ordering::SeqCst), 0);
    let resolver = ArtifactResolver::new(tracked(path).await.unwrap(), Some(remote.clone()));
    assert_eq!(
        resolver.get_manifest(&digest).await.unwrap(),
        manifest(blob)
    );
    remote.offline.store(true, Ordering::SeqCst);
    assert_eq!(
        resolver.get_manifest(&digest).await.unwrap(),
        manifest(blob)
    );
    assert_eq!(resolver.get_blob(&blob).await.unwrap(), b"module"[..]);
}

#[tokio::test]
async fn corrupt_local_sqlite_content_never_contacts_remote_or_repairs_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local");
    let local = tracked(path.clone()).await.unwrap();
    let remote = tracked(dir.path().join("remote")).await.unwrap();
    let content = Bytes::from_static(b"module");
    let (blob, _) = local.inner.put_blob(content.clone()).await.unwrap();
    let digest = local.inner.put_manifest(manifest(blob)).await.unwrap();
    let _ = remote.inner.put_blob(content).await.unwrap();
    let _ = remote.inner.put_manifest(manifest(blob)).await.unwrap();
    let connection =
        rusqlite::Connection::open(path.join("publication/artifacts.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE blobs SET content = ?1",
            [b"corrupt blob".as_slice()],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE manifests SET content = ?1",
            [b"corrupt manifest".as_slice()],
        )
        .unwrap();
    let resolver = ArtifactResolver::new(local.clone(), Some(remote.clone()));
    assert!(
        matches!(resolver.get_blob(&blob).await, Err(ArtifactError::DigestMismatch { expected, .. }) if expected == blob)
    );
    assert!(
        matches!(resolver.get_manifest(&digest).await, Err(ArtifactError::DigestMismatch { expected, .. }) if expected == digest)
    );
    assert!(
        matches!(resolver.exist_blob(&blob).await, Err(ArtifactError::DigestMismatch { expected, .. }) if expected == blob)
    );
    assert_eq!(remote.reads.load(Ordering::SeqCst), 0);
    assert_eq!(remote.writes.load(Ordering::SeqCst), 0);
    assert_eq!(local.writes.load(Ordering::SeqCst), 0);
    let stored: Vec<u8> = connection
        .query_row("SELECT content FROM blobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, b"corrupt blob");
    let stored: Vec<u8> = connection
        .query_row("SELECT content FROM manifests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, b"corrupt manifest");
}
