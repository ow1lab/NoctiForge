#![allow(clippy::unwrap_used)]

use std::{path::Path, sync::Arc};

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use bytes::Bytes;
use filesystem::FilesystemRepository;
use rusqlite::Connection;

fn manifest(blob: &Bytes) -> ArtifactManifest {
    ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(blob),
            size: u64::try_from(blob.len()).unwrap(),
            media_type: "application/wasm".to_owned(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    }
}

fn database(root: &Path) -> Connection {
    Connection::open(root.join("publication/artifacts.sqlite3")).unwrap()
}

fn loose_file(root: &Path, tree: &str, digest: Digest, content: &[u8]) -> std::path::PathBuf {
    let hex = digest.to_string();
    let (prefix, suffix) = hex.split_at(2);
    let path = root.join(tree).join(prefix).join(suffix);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

#[tokio::test]
async fn cache_round_trips_canonical_yaml_and_empty_blobs_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let repository = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    assert!(root.join(".repository.lock").is_file());
    assert!(!root.join("publication").exists());
    let content = Bytes::from_static(b"cached module");
    let expected_manifest = manifest(&content);
    let serialized = serde_yaml::to_string(&expected_manifest).unwrap();
    let (blob, size) = repository.put_blob(content.clone()).await.unwrap();
    assert_eq!(size, expected_manifest.main.size);
    let digest = repository
        .put_manifest(expected_manifest.clone())
        .await
        .unwrap();
    assert_eq!(digest, Digest::new(serialized.as_bytes()));
    let (empty, size) = repository.put_blob(Bytes::new()).await.unwrap();
    assert_eq!(size, 0);
    assert_eq!(empty, Digest::new(b""));
    drop(repository);

    let reopened = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    assert_eq!(reopened.get_blob(&blob).await.unwrap(), content);
    assert!(reopened.exist_blob(&blob).await.unwrap());
    assert!(reopened.get_blob(&empty).await.unwrap().is_empty());
    assert_eq!(
        reopened.get_manifest(&digest).await.unwrap(),
        expected_manifest
    );
    assert_eq!(
        reopened.put_blob(content).await.unwrap(),
        (blob, expected_manifest.main.size)
    );
    assert_eq!(
        reopened.put_manifest(expected_manifest).await.unwrap(),
        digest
    );
    let stored: Vec<u8> = database(root)
        .query_row(
            "SELECT content FROM manifests WHERE digest = ?1",
            [digest.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, serialized.as_bytes());
    assert!(!root.join("blob").exists());
    assert!(!root.join("manifest").exists());
}

#[tokio::test]
async fn loose_files_are_ignored_and_untouched_by_reads_cache_writes_and_publications() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let content = Bytes::from_static(b"old module");
    let expected_manifest = manifest(&content);
    let blob = expected_manifest.main.digest;
    let digest = expected_manifest.digest().unwrap();
    let blob_file = loose_file(root, "blob", blob, &content);
    let manifest_file = loose_file(
        root,
        "manifest",
        digest,
        serde_yaml::to_string(&expected_manifest)
            .unwrap()
            .as_bytes(),
    );
    let repository = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    assert!(!repository.exist_blob(&blob).await.unwrap());
    assert!(
        matches!(repository.get_blob(&blob).await, Err(ArtifactError::NotFound(d)) if d == blob)
    );
    assert!(
        matches!(repository.get_manifest(&digest).await, Err(ArtifactError::NotFound(d)) if d == digest)
    );
    assert!(
        matches!(repository.put_manifest(expected_manifest.clone()).await, Err(ArtifactError::NotFound(d)) if d == blob)
    );
    std::fs::write(&blob_file, b"corrupt old blob").unwrap();
    std::fs::write(&manifest_file, b"corrupt old manifest").unwrap();
    assert_eq!(repository.put_blob(content.clone()).await.unwrap().0, blob);
    assert_eq!(
        repository
            .put_manifest(expected_manifest.clone())
            .await
            .unwrap(),
        digest
    );
    let publication =
        ArtifactPublication::new(digest, expected_manifest.clone(), content.clone()).unwrap();
    assert_eq!(repository.publish(publication).await.unwrap(), digest);
    assert_eq!(repository.get_blob(&blob).await.unwrap(), content);
    assert_eq!(
        repository.get_manifest(&digest).await.unwrap(),
        expected_manifest
    );
    assert_eq!(std::fs::read(blob_file).unwrap(), b"corrupt old blob");
    assert_eq!(
        std::fs::read(manifest_file).unwrap(),
        b"corrupt old manifest"
    );
}

#[tokio::test]
async fn corrupt_blob_reads_existence_and_puts_fail_closed_without_repair() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let repository = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    let content = Bytes::from_static(b"original blob");
    let expected_manifest = manifest(&content);
    let (blob, _) = repository.put_blob(content.clone()).await.unwrap();
    let connection = database(root);
    connection
        .execute(
            "UPDATE blobs SET content = ?1",
            [b"corrupt blob".as_slice()],
        )
        .unwrap();
    for result in [
        repository.get_blob(&blob).await.map(|_| ()),
        repository.exist_blob(&blob).await.map(|_| ()),
        repository.put_blob(content).await.map(|_| ()),
        repository.put_manifest(expected_manifest).await.map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(ArtifactError::DigestMismatch { expected, .. }) if expected == blob)
        );
    }
    let stored: Vec<u8> = connection
        .query_row("SELECT content FROM blobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, b"corrupt blob");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM manifests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn corrupt_manifest_reads_and_puts_fail_closed_without_repair() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let repository = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    let content = Bytes::from_static(b"module");
    let _ = repository.put_blob(content.clone()).await.unwrap();
    let expected_manifest = manifest(&content);
    let digest = repository
        .put_manifest(expected_manifest.clone())
        .await
        .unwrap();
    let connection = database(root);
    connection
        .execute(
            "UPDATE manifests SET content = ?1",
            [b"corrupt manifest".as_slice()],
        )
        .unwrap();
    assert!(
        matches!(repository.get_manifest(&digest).await, Err(ArtifactError::DigestMismatch { expected, .. }) if expected == digest)
    );
    assert!(
        matches!(repository.put_manifest(expected_manifest).await, Err(ArtifactError::DigestMismatch { expected, .. }) if expected == digest)
    );
    let stored: Vec<u8> = connection
        .query_row("SELECT content FROM manifests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, b"corrupt manifest");
}

#[tokio::test]
async fn conflicting_manifest_blob_reference_is_rejected_by_reads_cache_and_publication() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let repository = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    let content = Bytes::from_static(b"module");
    let _ = repository.put_blob(content.clone()).await.unwrap();
    let (other, _) = repository
        .put_blob(Bytes::from_static(b"other module"))
        .await
        .unwrap();
    let expected_manifest = manifest(&content);
    let digest = repository
        .put_manifest(expected_manifest.clone())
        .await
        .unwrap();
    let connection = database(root);
    connection
        .execute("UPDATE manifests SET blob_digest = ?1", [other.to_string()])
        .unwrap();
    assert!(matches!(
        repository.get_manifest(&digest).await,
        Err(ArtifactError::Storage(_))
    ));
    assert!(matches!(
        repository.put_manifest(expected_manifest.clone()).await,
        Err(ArtifactError::Storage(_))
    ));
    let publication = ArtifactPublication::new(digest, expected_manifest, content).unwrap();
    assert!(matches!(
        repository.publish(publication).await,
        Err(ArtifactError::Storage(_))
    ));
    let stored: String = connection
        .query_row("SELECT blob_digest FROM manifests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, other.to_string());
}

#[tokio::test]
async fn missing_entries_and_invalid_manifest_yaml_are_reported() {
    let directory = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(directory.path().to_path_buf())
        .await
        .unwrap();
    let content = Bytes::from_static(b"missing module");
    let expected_manifest = manifest(&content);
    let blob = expected_manifest.main.digest;
    let digest = expected_manifest.digest().unwrap();
    assert!(
        matches!(repository.put_manifest(expected_manifest).await, Err(ArtifactError::NotFound(d)) if d == blob)
    );
    assert!(
        matches!(repository.get_blob(&blob).await, Err(ArtifactError::NotFound(d)) if d == blob)
    );
    assert!(
        matches!(repository.get_manifest(&digest).await, Err(ArtifactError::NotFound(d)) if d == digest)
    );
    let _ = repository.put_blob(content).await.unwrap();
    let invalid = b"not: a manifest";
    let digest = Digest::new(invalid);
    database(directory.path())
        .execute(
            "INSERT INTO manifests (digest, blob_digest, content) VALUES (?1, ?2, ?3)",
            rusqlite::params![digest.to_string(), blob.to_string(), invalid.as_slice()],
        )
        .unwrap();
    assert!(matches!(
        repository.get_manifest(&digest).await,
        Err(ArtifactError::Yaml(_))
    ));
}

#[tokio::test]
async fn failed_cache_transactions_preserve_existing_content_and_allow_retry() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let repository = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    let (existing, _) = repository
        .put_blob(Bytes::from_static(b"existing module"))
        .await
        .unwrap();
    let connection = database(root);
    connection.execute_batch("CREATE TRIGGER reject_blob AFTER INSERT ON blobs BEGIN SELECT RAISE(ABORT, 'injected blob failure'); END;").unwrap();
    let content = Bytes::from_static(b"retry module");
    let expected_manifest = manifest(&content);
    let blob = expected_manifest.main.digest;
    assert!(matches!(
        repository.put_blob(content.clone()).await,
        Err(ArtifactError::Storage(_))
    ));
    assert!(!repository.exist_blob(&blob).await.unwrap());
    connection
        .execute_batch("DROP TRIGGER reject_blob;")
        .unwrap();
    let _ = repository.put_blob(content).await.unwrap();
    connection.execute_batch("CREATE TRIGGER reject_manifest AFTER INSERT ON manifests BEGIN SELECT RAISE(ABORT, 'injected manifest failure'); END;").unwrap();
    let digest = expected_manifest.digest().unwrap();
    assert!(matches!(
        repository.put_manifest(expected_manifest.clone()).await,
        Err(ArtifactError::Storage(_))
    ));
    assert!(matches!(
        repository.get_manifest(&digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(repository.exist_blob(&blob).await.unwrap());
    assert!(repository.exist_blob(&existing).await.unwrap());
    connection
        .execute_batch("DROP TRIGGER reject_manifest;")
        .unwrap();
    drop(repository);
    let reopened = FilesystemRepository::new(root.to_path_buf()).await.unwrap();
    assert_eq!(
        reopened.put_manifest(expected_manifest).await.unwrap(),
        digest
    );
}

#[tokio::test]
async fn concurrent_cache_and_publication_writes_and_reads_are_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap(),
    );
    let mut tasks = tokio::task::JoinSet::new();
    for content in [
        Bytes::from_static(b"shared module"),
        Bytes::from_static(b"other module"),
    ]
    .into_iter()
    .cycle()
    .take(24)
    {
        let repository = Arc::clone(&repository);
        tasks.spawn(async move {
            let expected_manifest = manifest(&content);
            let digest = expected_manifest.digest().unwrap();
            let publication =
                ArtifactPublication::new(digest, expected_manifest.clone(), content.clone())
                    .unwrap();
            assert_eq!(
                repository.put_blob(content.clone()).await.unwrap().0,
                expected_manifest.main.digest
            );
            assert_eq!(
                repository
                    .get_blob(&expected_manifest.main.digest)
                    .await
                    .unwrap(),
                content
            );
            assert_eq!(repository.publish(publication).await.unwrap(), digest);
            assert_eq!(
                repository
                    .put_manifest(expected_manifest.clone())
                    .await
                    .unwrap(),
                digest
            );
            assert_eq!(
                repository.get_manifest(&digest).await.unwrap(),
                expected_manifest
            );
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    let connection = database(directory.path());
    let counts: (i64, i64) = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM blobs), (SELECT COUNT(*) FROM manifests)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (2, 2));
}

#[tokio::test]
async fn filesystem_errors_are_reported() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("file");
    std::fs::write(&root, b"not a directory").unwrap();
    assert!(matches!(
        FilesystemRepository::new(root).await,
        Err(ArtifactError::Io(_))
    ));
}
