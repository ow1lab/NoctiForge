use artifact_core::manifest::{ArtifactManifest, Descriptor, RuntimeSpec};
use artifact_core::{ArtifactError, ArtifactPublication, ArtifactResources, Digest};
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
fn absent_resources_preserve_existing_canonical_bytes() {
    let manifest = manifest();
    let expected = format!(
        "schema_version: 1\nmain:\n  digest: {}\n  size: 4\n  media_type: application/wasm\nruntime: wasm\n",
        manifest.main.digest
    );
    assert_eq!(serde_yaml::to_string(&manifest).unwrap(), expected);
}

#[test]
fn declarations_are_immutable_publication_identity() {
    let plain = manifest();
    let mut declared = plain.clone();
    declared.resources = Some(ArtifactResources {
        handler_fuel: Some(1234),
        ..Default::default()
    });
    let publication = ArtifactPublication::new(
        declared.digest().unwrap(),
        declared.clone(),
        Bytes::from_static(b"wasm"),
    )
    .unwrap();
    assert_ne!(publication.digest(), plain.digest().unwrap());
    assert_eq!(publication.manifest().resources, declared.resources);
}

#[test]
fn publication_rejects_zero_and_unrepresentable_declarations() {
    for resources in [
        ArtifactResources {
            handler_fuel: Some(0),
            ..Default::default()
        },
        ArtifactResources {
            memory_bytes: Some(0),
            ..Default::default()
        },
        ArtifactResources {
            memory_bytes: Some(4_294_967_296),
            ..Default::default()
        },
        ArtifactResources {
            response_bytes: Some(4_294_967_296),
            ..Default::default()
        },
        ArtifactResources {
            response_bytes: Some(u64::MAX),
            ..Default::default()
        },
        ArtifactResources {
            handler_timeout_ms: Some(0),
            ..Default::default()
        },
    ] {
        let mut manifest = manifest();
        manifest.resources = Some(resources);
        let expected = Digest::new(serde_yaml::to_string(&manifest).unwrap().as_bytes());
        assert!(matches!(
            ArtifactPublication::new(expected, manifest, Bytes::from_static(b"wasm")),
            Err(ArtifactError::InvalidResources(_))
        ));
    }
}

#[test]
fn recognized_declarations_cannot_be_null_negative_or_overflowed() {
    let yaml = serde_yaml::to_string(&manifest()).unwrap();
    for value in ["null", "-1", "18446744073709551616", "not-a-number"] {
        assert!(
            serde_yaml::from_str::<ArtifactManifest>(&format!(
                "{yaml}resources:\n  handler_fuel: {value}\n"
            ))
            .is_err()
        );
    }
}
