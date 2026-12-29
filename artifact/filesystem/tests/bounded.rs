use artifact_core::{
    ArtifactError, ArtifactReadLimits, ArtifactRepository, ArtifactResolver,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use filesystem::FilesystemRepository;
use std::sync::Arc;

#[tokio::test]
async fn bounded_reads_accept_exact_limits_and_reject_actual_excess() {
    let root = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(root.path().to_path_buf())
        .await
        .unwrap();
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
    let length = serde_yaml::to_string(&manifest).unwrap().len();
    let address = repository.put_manifest(manifest.clone()).await.unwrap();
    assert_eq!(
        repository
            .get_blob_bounded(&digest, 4)
            .await
            .unwrap()
            .as_ref(),
        b"wasm"
    );
    assert!(matches!(
        repository.get_blob_bounded(&digest, 3).await,
        Err(ArtifactError::ResourceExhausted("stored artifact"))
    ));
    assert_eq!(
        repository
            .get_manifest_bounded(
                &address,
                ArtifactReadLimits {
                    manifest_bytes: length,
                    blob_bytes: 4
                }
            )
            .await
            .unwrap(),
        manifest
    );
    assert!(matches!(
        repository
            .get_manifest_bounded(
                &address,
                ArtifactReadLimits {
                    manifest_bytes: length.checked_sub(1).unwrap(),
                    blob_bytes: 4
                }
            )
            .await,
        Err(ArtifactError::ResourceExhausted("manifest"))
    ));
}

#[tokio::test]
async fn actual_lengths_are_checked_before_integrity_verification_and_manifest_parsing() {
    let root = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(root.path().to_path_buf())
        .await
        .unwrap();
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
    let address = repository.put_manifest(manifest).await.unwrap();
    let connection =
        rusqlite::Connection::open(root.path().join("publication/artifacts.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE blobs SET content = zeroblob(65536) WHERE digest = ?1",
            [digest.to_string()],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE manifests SET content = zeroblob(65536) WHERE digest = ?1",
            [address.to_string()],
        )
        .unwrap();
    assert!(matches!(
        repository.get_blob_bounded(&digest, 4).await,
        Err(ArtifactError::ResourceExhausted("stored artifact"))
    ));
    assert!(matches!(
        repository
            .get_manifest_bounded(
                &address,
                ArtifactReadLimits {
                    manifest_bytes: 1024,
                    blob_bytes: 4
                }
            )
            .await,
        Err(ArtifactError::ResourceExhausted("manifest"))
    ));
}

#[tokio::test]
async fn resolver_bounds_independent_downloads_and_caches_complete_offline_artifacts() {
    let local_root = tempfile::tempdir().unwrap();
    let remote_root = tempfile::tempdir().unwrap();
    let local = Arc::new(
        FilesystemRepository::new(local_root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let remote = Arc::new(
        FilesystemRepository::new(remote_root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let (digest, size) = remote.put_blob(b"wasm".as_slice().into()).await.unwrap();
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
    let address = remote.put_manifest(manifest).await.unwrap();
    let resolver = ArtifactResolver::new(local.clone(), Some(remote));
    let manifest = resolver
        .get_manifest_bounded(
            &address,
            ArtifactReadLimits {
                manifest_bytes: 1024,
                blob_bytes: 3,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        local.get_blob(&digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(matches!(
        local.get_manifest(&address).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(matches!(
        resolver.get_blob_bounded(&digest, 3).await,
        Err(ArtifactError::ResourceExhausted("stored artifact"))
    ));
    assert!(matches!(
        local.get_blob(&digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(matches!(
        resolver.cache_manifest(&address, manifest.clone()).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert_eq!(
        resolver
            .get_blob_bounded(&digest, 4)
            .await
            .unwrap()
            .as_ref(),
        b"wasm"
    );
    resolver
        .cache_manifest(&address, manifest.clone())
        .await
        .unwrap();
    let offline = ArtifactResolver::new(local, None);
    assert_eq!(
        offline
            .get_manifest_bounded(
                &address,
                ArtifactReadLimits {
                    manifest_bytes: 1024,
                    blob_bytes: 4
                }
            )
            .await
            .unwrap(),
        manifest
    );
    assert_eq!(
        offline.get_blob_bounded(&digest, 4).await.unwrap().as_ref(),
        b"wasm"
    );
    assert_eq!(manifest.main.digest, digest);
}
