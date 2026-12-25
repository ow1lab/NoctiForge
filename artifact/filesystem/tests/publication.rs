#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use bytes::Bytes;
use filesystem::FilesystemRepository;

fn manifest(blob: &Bytes, media_type: &str) -> ArtifactManifest {
    ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(blob),
            size: u64::try_from(blob.len()).unwrap(),
            media_type: media_type.to_owned(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    }
}

fn publication(blob: Bytes, media_type: &str) -> ArtifactPublication {
    let manifest = manifest(&blob, media_type);
    ArtifactPublication::new(manifest.digest().unwrap(), manifest, blob).unwrap()
}

async fn assert_published(repository: &FilesystemRepository, publication: &ArtifactPublication) {
    assert_eq!(
        repository
            .get_manifest(&publication.digest())
            .await
            .unwrap(),
        *publication.manifest()
    );
    assert_eq!(
        repository
            .get_blob(&publication.manifest().main.digest)
            .await
            .unwrap(),
        *publication.blob()
    );
    assert!(
        repository
            .exist_blob(&publication.manifest().main.digest)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn validated_publication_is_readable_after_reopen_and_idempotent_retry() {
    let directory = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    assert!(!directory.path().join("publication").exists());
    let publication = publication(Bytes::from_static(b"published module"), "application/wasm");
    let digest = publication.digest();
    assert!(matches!(
        repository.get_manifest(&digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(
        !repository
            .exist_blob(&publication.manifest().main.digest)
            .await
            .unwrap()
    );

    assert_eq!(
        repository.publish(publication.clone()).await.unwrap(),
        digest
    );
    assert_published(&repository, &publication).await;
    assert_eq!(
        repository.publish(publication.clone()).await.unwrap(),
        digest
    );
    drop(repository);

    let reopened = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    assert_published(&reopened, &publication).await;
    assert_eq!(reopened.publish(publication).await.unwrap(), digest);
    assert!(
        directory
            .path()
            .join("publication/artifacts.sqlite3")
            .is_file()
    );
    assert!(!directory.path().join("manifest").exists());
    assert!(!directory.path().join("blob").exists());
}

#[tokio::test]
async fn invalid_publications_do_not_create_storage_or_expose_content() {
    let directory = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    let blob = Bytes::from_static(b"validated first");
    let original = manifest(&blob, "application/wasm");
    let digest = original.digest().unwrap();
    let mut invalid = original.clone();
    invalid.schema_version = 999;
    assert!(matches!(
        ArtifactPublication::new(invalid.digest().unwrap(), invalid, blob.clone()),
        Err(ArtifactError::UnsupportedSchemaVersion(999))
    ));
    let mut invalid = original.clone();
    invalid.main.size = 999;
    assert!(matches!(
        ArtifactPublication::new(invalid.digest().unwrap(), invalid, blob.clone()),
        Err(ArtifactError::SizeMismatch { .. })
    ));
    assert!(matches!(
        ArtifactPublication::new(digest, original.clone(), Bytes::from_static(b"wrong")),
        Err(ArtifactError::DigestMismatch { .. })
    ));
    assert!(matches!(
        ArtifactPublication::new(Digest::new(b"wrong manifest"), original.clone(), blob),
        Err(ArtifactError::DigestMismatch { .. })
    ));
    assert!(matches!(
        repository.get_manifest(&digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(!repository.exist_blob(&original.main.digest).await.unwrap());
    assert!(!directory.path().join("publication").exists());
}

#[tokio::test]
async fn publications_share_blobs_and_independent_cache_contents() {
    let directory = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    let blob = Bytes::from_static(b"shared module");
    let (blob_digest, _) = repository.put_blob(blob.clone()).await.unwrap();
    let cached_manifest = manifest(&blob, "cache/wasm");
    let cached_digest = repository
        .put_manifest(cached_manifest.clone())
        .await
        .unwrap();
    assert!(
        directory
            .path()
            .join("publication/artifacts.sqlite3")
            .is_file()
    );
    let first = publication(blob.clone(), "application/wasm");
    let second = publication(blob.clone(), "application/alternate-wasm");
    assert_ne!(first.digest(), second.digest());
    assert_eq!(
        repository.publish(first.clone()).await.unwrap(),
        first.digest()
    );
    assert_eq!(
        repository.publish(second.clone()).await.unwrap(),
        second.digest()
    );
    assert_published(&repository, &first).await;
    assert_published(&repository, &second).await;
    assert_eq!(
        repository.get_manifest(&cached_digest).await.unwrap(),
        cached_manifest
    );
    assert_eq!(repository.get_blob(&blob_digest).await.unwrap(), blob);

    let reopened = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    assert_published(&reopened, &first).await;
    assert_published(&reopened, &second).await;
    assert_eq!(
        reopened.get_manifest(&cached_digest).await.unwrap(),
        cached_manifest
    );
}

#[tokio::test]
async fn committed_publications_ignore_legacy_trees() {
    let directory = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    let publication = publication(
        Bytes::from_static(b"authoritative module"),
        "application/wasm",
    );
    assert_eq!(
        repository
            .put_blob(publication.blob().clone())
            .await
            .unwrap()
            .0,
        publication.manifest().main.digest
    );
    assert_eq!(
        repository
            .put_manifest(publication.manifest().clone())
            .await
            .unwrap(),
        publication.digest()
    );
    assert_eq!(
        repository.publish(publication.clone()).await.unwrap(),
        publication.digest()
    );
    for (tree, digest) in [
        ("blob", publication.manifest().main.digest),
        ("manifest", publication.digest()),
    ] {
        let hex = digest.to_string();
        let (prefix, suffix) = hex.split_at(2);
        let path = directory.path().join(tree).join(prefix).join(suffix);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"corrupt legacy cache").unwrap();
    }
    assert_published(&repository, &publication).await;
}

#[tokio::test]
async fn concurrent_same_and_different_publications_are_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap(),
    );
    let same = publication(
        Bytes::from_static(b"concurrent shared module"),
        "application/wasm",
    );
    let different = publication(
        Bytes::from_static(b"concurrent different module"),
        "application/wasm",
    );
    let shared = publication(same.blob().clone(), "application/alternate-wasm");
    let mut tasks = tokio::task::JoinSet::new();
    for publication in [same.clone(), different.clone(), shared.clone()]
        .into_iter()
        .cycle()
        .take(24)
    {
        let repository = Arc::clone(&repository);
        tasks.spawn(async move {
            let expected = publication.digest();
            assert_eq!(repository.publish(publication).await.unwrap(), expected);
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    for publication in [&same, &different, &shared] {
        assert_published(&repository, publication).await;
    }
    drop(repository);
    let reopened = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    for publication in [&same, &different, &shared] {
        assert_published(&reopened, publication).await;
    }
}

#[tokio::test]
async fn manifest_write_failure_rolls_back_without_removing_shared_or_cached_blobs() {
    let directory = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    let existing = publication(
        Bytes::from_static(b"preexisting shared module"),
        "application/wasm",
    );
    assert_eq!(
        repository.publish(existing.clone()).await.unwrap(),
        existing.digest()
    );
    let cached_blob = Bytes::from_static(b"preexisting cached blob");
    let (cached_digest, _) = repository.put_blob(cached_blob.clone()).await.unwrap();

    // Intentional storage fault injection: reject the second transactional write
    // through SQLite itself, without adding a test-only public interface.
    let connection =
        rusqlite::Connection::open(directory.path().join("publication/artifacts.sqlite3")).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_publication BEFORE INSERT ON manifests
         BEGIN SELECT RAISE(ABORT, 'injected manifest write failure'); END;",
        )
        .unwrap();
    let new = publication(
        Bytes::from_static(b"rolled back new module"),
        "application/wasm",
    );
    let shared = publication(existing.blob().clone(), "application/alternate-wasm");
    let cached = publication(cached_blob.clone(), "application/wasm");
    for publication in [&new, &shared, &cached] {
        assert!(matches!(
            repository.publish(publication.clone()).await,
            Err(ArtifactError::Storage(_))
        ));
        assert!(matches!(
            repository.get_manifest(&publication.digest()).await,
            Err(ArtifactError::NotFound(_))
        ));
    }
    assert!(
        !repository
            .exist_blob(&new.manifest().main.digest)
            .await
            .unwrap()
    );
    assert!(matches!(
        repository.get_blob(&new.manifest().main.digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert_published(&repository, &existing).await;
    assert_eq!(
        repository.get_blob(&cached_digest).await.unwrap(),
        cached_blob
    );
    connection
        .execute_batch("DROP TRIGGER reject_publication;")
        .unwrap();
    drop(connection);
    drop(repository);

    let reopened = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    assert!(
        !reopened
            .exist_blob(&new.manifest().main.digest)
            .await
            .unwrap()
    );
    for publication in [&new, &shared, &cached] {
        assert_eq!(
            reopened.publish(publication.clone()).await.unwrap(),
            publication.digest()
        );
        assert_published(&reopened, publication).await;
    }
    assert_published(&reopened, &existing).await;
    assert_eq!(
        reopened.get_blob(&cached_digest).await.unwrap(),
        cached_blob
    );
}
