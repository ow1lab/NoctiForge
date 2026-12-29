use std::fs;

use filesystem::{CleanupReport, LocalCleanup};

#[test]
fn cleanup_preserves_root_and_unmanaged_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("blob/aa")).unwrap();
    fs::create_dir_all(root.join("manifest/bb")).unwrap();
    fs::write(root.join("blob/aa/blob"), b"module").unwrap();
    fs::write(root.join("manifest/bb/manifest"), b"manifest").unwrap();
    fs::write(root.join("config"), b"keep me").unwrap();
    fs::create_dir_all(root.join("other")).unwrap();
    fs::write(root.join("other/file"), b"keep me too").unwrap();
    let cleaner = LocalCleanup::new(root.to_path_buf());
    let expected = CleanupReport {
        files: 2,
        bytes: 14,
    };
    assert_eq!(cleaner.clean(true).unwrap(), expected);
    assert!(root.join("blob/aa/blob").is_file());
    assert!(root.join("manifest/bb/manifest").is_file());
    assert_eq!(cleaner.clean(false).unwrap(), expected);
    assert!(root.is_dir());
    assert!(root.join("config").is_file());
    assert!(root.join("other/file").is_file());
    assert!(!root.join("blob").exists());
    assert!(!root.join("manifest").exists());
    assert_eq!(cleaner.clean(false).unwrap(), CleanupReport::default());
}

#[tokio::test]
async fn cleanup_removes_published_artifacts_only_after_dry_run() {
    use artifact_core::{
        ArtifactPublication, ArtifactRepository, Digest,
        manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
    };
    use filesystem::FilesystemRepository;

    let dir = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(dir.path().to_path_buf())
        .await
        .unwrap();
    let blob = b"wasm".as_slice().into();
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(b"wasm"),
            size: 4,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    let digest = manifest.digest().unwrap();
    assert_eq!(
        repository
            .publish(ArtifactPublication::new(digest, manifest, blob).unwrap())
            .await
            .unwrap(),
        digest
    );
    drop(repository);

    let cleaner = LocalCleanup::new(dir.path().to_path_buf());
    let preview = cleaner.clean(true).unwrap();
    assert!(preview.files > 0);
    assert!(preview.bytes > 0);
    let repository = FilesystemRepository::new(dir.path().to_path_buf())
        .await
        .unwrap();
    assert!(repository.get_manifest(&digest).await.is_ok());
    drop(repository);
    let removed = cleaner.clean(false).unwrap();
    assert_eq!(removed, preview);
    assert!(dir.path().is_dir());
    let repository = FilesystemRepository::new(dir.path().to_path_buf())
        .await
        .unwrap();
    assert!(repository.get_manifest(&digest).await.is_err());
}

#[test]
fn empty_and_nonexistent_repositories_are_noops() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("missing");
    let cleaner = LocalCleanup::new(root.clone());
    for dry_run in [true, false] {
        assert_eq!(cleaner.clean(dry_run).unwrap(), CleanupReport::default());
        assert!(!root.exists());
    }
    fs::create_dir_all(root.join("blob/aa")).unwrap();
    fs::create_dir_all(root.join("manifest")).unwrap();
    assert_eq!(cleaner.clean(true).unwrap(), CleanupReport::default());
    assert!(root.join("blob/aa").is_dir());
    assert_eq!(cleaner.clean(false).unwrap(), CleanupReport::default());
    assert!(root.is_dir());
}

#[cfg(unix)]
#[test]
fn cleanup_never_follows_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("important"), b"do not delete").unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("blob/aa")).unwrap();
    symlink(outside.path(), root.join("manifest")).unwrap();
    symlink(outside.path(), root.join("publication")).unwrap();
    symlink(outside.path(), root.join("blob/aa/link")).unwrap();
    symlink(
        outside.path().join("important"),
        root.join("blob/file-link"),
    )
    .unwrap();
    symlink(outside.path().join("missing"), root.join("blob/dangling")).unwrap();
    let cleaner = LocalCleanup::new(root.to_path_buf());
    assert_eq!(
        cleaner.clean(true).unwrap(),
        CleanupReport { files: 5, bytes: 0 }
    );
    assert!(
        root.join("manifest")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        cleaner.clean(false).unwrap(),
        CleanupReport { files: 5, bytes: 0 }
    );
    assert_eq!(
        fs::read(outside.path().join("important")).unwrap(),
        b"do not delete"
    );
    assert!(root.is_dir());
}

#[cfg(unix)]
#[test]
fn symlink_repository_root_is_rejected() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(outside.path().join("blob")).unwrap();
    fs::write(outside.path().join("blob/important"), b"keep").unwrap();
    let root = dir.path().join("repository");
    symlink(outside.path(), &root).unwrap();
    assert!(LocalCleanup::new(root).clean(false).is_err());
    assert!(outside.path().join("blob/important").is_file());
}
