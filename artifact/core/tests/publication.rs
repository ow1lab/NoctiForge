use artifact_core::{
    ArtifactError, ArtifactPublication, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use bytes::Bytes;

fn manifest() -> ArtifactManifest {
    ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(b"wasm"),
            size: 4,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    }
}

#[test]
fn publication_rejects_an_unsupported_manifest_schema_version() {
    let mut manifest = manifest();
    manifest.schema_version = 2;
    let expected = Digest::new(serde_yaml::to_string(&manifest).unwrap().as_bytes());
    let result = ArtifactPublication::new(expected, manifest, Bytes::from_static(b"wasm"));
    assert!(matches!(
        result,
        Err(ArtifactError::UnsupportedSchemaVersion(2))
    ));
}

#[test]
fn publication_rejects_a_blob_that_does_not_match_the_manifest() {
    let manifest = manifest();
    let expected = manifest.digest().unwrap();
    let result = ArtifactPublication::new(expected, manifest, Bytes::from_static(b"wrong"));
    assert!(matches!(result, Err(ArtifactError::DigestMismatch { .. })));
}

#[test]
fn publication_rejects_an_incorrect_descriptor_size() {
    let mut manifest = manifest();
    manifest.main.size = 10;
    let expected = manifest.digest().unwrap();
    let result = ArtifactPublication::new(expected, manifest, Bytes::from_static(b"wasm"));
    assert!(matches!(
        result,
        Err(ArtifactError::SizeMismatch {
            expected: 10,
            actual: 4
        })
    ));
}

#[test]
fn publication_rejects_a_different_manifest_address() {
    let result = ArtifactPublication::new(
        Digest::new(b"different"),
        manifest(),
        Bytes::from_static(b"wasm"),
    );
    assert!(matches!(result, Err(ArtifactError::DigestMismatch { .. })));
}

#[test]
fn publication_retains_the_validated_complete_artifact() {
    let manifest = manifest();
    let expected = manifest.digest().unwrap();
    let publication =
        ArtifactPublication::new(expected, manifest.clone(), Bytes::from_static(b"wasm")).unwrap();
    assert_eq!(publication.digest(), expected);
    assert_eq!(publication.blob().as_ref(), b"wasm");
    assert_eq!(publication.manifest().schema_version, 1);
    assert_eq!(
        serde_yaml::from_slice::<ArtifactManifest>(publication.manifest_content()).unwrap(),
        manifest
    );
}
