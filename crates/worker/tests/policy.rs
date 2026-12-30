#![allow(clippy::all, clippy::pedantic, clippy::nursery, clippy::unwrap_used)]

use std::sync::Arc;

use artifact_core::{
    ArtifactPublication, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, ArtifactResources, Descriptor, RuntimeSpec},
};
use filesystem::FilesystemRepository;
use runtime_core::{InvokeRequest, RuntimeError, RuntimeKind};
use runtime_wasm::WasmEngine;
use worker::{
    Worker, WorkerPolicy, config::PoolConfig, error::WorkerError, pool::InstancePool,
    registry::RuntimeRegistry,
};

async fn setup(
    source: &str,
    resources: Option<ArtifactResources>,
    policy: WorkerPolicy,
) -> (Worker, Digest, tempfile::TempDir) {
    setup_bytes(
        wat::parse_str(source).unwrap(),
        "application/wasm",
        resources,
        policy,
    )
    .await
}

async fn setup_bytes(
    blob: Vec<u8>,
    media_type: &str,
    resources: Option<ArtifactResources>,
    policy: WorkerPolicy,
) -> (Worker, Digest, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(
        FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap(),
    );
    let manifest = ArtifactManifest {
        schema_version: 1,
        runtime: RuntimeSpec::Wasm,
        main: Descriptor {
            digest: Digest::new(&blob),
            size: u64::try_from(blob.len()).unwrap(),
            media_type: media_type.into(),
        },
        resources,
    };
    let digest = repo
        .publish(
            ArtifactPublication::new(manifest.digest().unwrap(), manifest, blob.into()).unwrap(),
        )
        .await
        .unwrap();
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    let pool = InstancePool::new(Arc::new(registry), PoolConfig::default());
    (
        Worker::with_policy(pool, repo, policy).unwrap(),
        digest,
        dir,
    )
}

const GUEST: &str = r#"(module
    (memory (export "memory") 1)
    (data (i32.const 16) "\0a\02ok")
    (func (export "alloc") (param i32) (result i32) i32.const 1024)
    (func (export "run") (param i32 i32) (result i64) i64.const 68719476740)
    (func (export "dealloc") (param i32 i32)))"#;
fn request() -> InvokeRequest {
    InvokeRequest {
        payload: vec![],
        context: Some(runtime_core::Context {
            invocation_id: noctiforge_observability::new_id(),
            ..Default::default()
        }),
    }
}

#[tokio::test]
async fn independent_declarations_replace_defaults_without_rewriting_manifest() {
    let mut policy = WorkerPolicy::default();
    policy.defaults.memory_bytes = 65536;
    policy.defaults.handler_fuel = 100;
    // Higher than the default but below the ceiling, with other fields omitted.
    let resources = ArtifactResources {
        handler_fuel: Some(1000),
        ..Default::default()
    };
    let (worker, artifact, _dir) = setup(GUEST, Some(resources), policy).await;
    for _ in 0..3 {
        assert!(worker.invoke(artifact, request()).await.is_ok());
    }
}

#[tokio::test]
async fn initial_memory_and_complete_response_are_limited() {
    for resources in [
        ArtifactResources {
            memory_bytes: Some(65535),
            ..Default::default()
        },
        ArtifactResources {
            response_bytes: Some(3),
            ..Default::default()
        },
    ] {
        let (worker, artifact, _dir) = setup(GUEST, Some(resources), WorkerPolicy::default()).await;
        assert!(matches!(
            worker.invoke(artifact, request()).await,
            Err(WorkerError::Runtime(RuntimeError::ResourceExhausted(_)))
        ));
        assert!(worker.available_capacity() > 0);
    }
}

#[tokio::test]
async fn stored_and_decoded_caps_apply_to_raw_and_concatenated_zstd() {
    let raw = wat::parse_str(GUEST).unwrap();
    let middle = raw.len() / 2;
    let first = zstd::stream::encode_all(&raw[..middle], 1).unwrap();
    let second = zstd::stream::encode_all(&raw[middle..], 1).unwrap();
    let compressed = [first, second].concat();
    for (bytes, media) in [
        (raw.clone(), "application/wasm"),
        (compressed.clone(), "application/wasm+zstd"),
    ] {
        let mut policy = WorkerPolicy::default();
        policy.module_bytes = raw.len();
        policy.blob_bytes = bytes.len();
        let (worker, artifact, _dir) =
            setup_bytes(bytes.clone(), media, None, policy.clone()).await;
        assert!(
            worker.invoke(artifact, request()).await.is_ok(),
            "exact limits"
        );
        policy.module_bytes -= 1;
        let (worker, artifact, _dir) = setup_bytes(bytes, media, None, policy).await;
        assert!(matches!(
            worker.invoke(artifact, request()).await,
            Err(WorkerError::Runtime(RuntimeError::ResourceExhausted(
                "decoded artifact"
            )))
        ));
    }
    let mut policy = WorkerPolicy::default();
    policy.blob_bytes = raw.len() - 1;
    let (worker, artifact, _dir) = setup_bytes(raw, "application/wasm", None, policy).await;
    assert!(matches!(
        worker.invoke(artifact, request()).await,
        Err(WorkerError::Artifact(
            artifact_core::ArtifactError::ResourceExhausted(_)
        ))
    ));
    for bytes in [vec![0xff; 10], compressed[..compressed.len() - 1].to_vec()] {
        let (worker, artifact, _dir) = setup_bytes(
            bytes,
            "application/wasm+zstd",
            None,
            WorkerPolicy::default(),
        )
        .await;
        assert!(worker.invoke(artifact, request()).await.is_err());
        assert!(worker.available_capacity() > 0);
    }
}

#[tokio::test]
async fn false_descriptor_size_is_rejected_without_executing_guest() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(
        FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap(),
    );
    let bytes = wat::parse_str(GUEST).unwrap();
    let (digest, _) = repo.put_blob(bytes.into()).await.unwrap();
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest,
            size: 1,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    let artifact = repo.put_manifest(manifest).await.unwrap();
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    let pool = InstancePool::new(Arc::new(registry), PoolConfig::default());
    let worker = Worker::new(pool, repo);
    assert!(matches!(
        worker.invoke(artifact, request()).await,
        Err(WorkerError::Artifact(
            artifact_core::ArtifactError::SizeMismatch { .. }
        ))
    ));
}

#[tokio::test]
async fn worker_policy_cannot_be_bypassed_by_a_previously_warmed_pool() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(
        FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap(),
    );
    let bytes = wat::parse_str(GUEST).unwrap();
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(&bytes),
            size: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    let artifact = repo
        .publish(
            ArtifactPublication::new(manifest.digest().unwrap(), manifest, bytes.clone().into())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    let pool = InstancePool::new(Arc::new(registry), PoolConfig::default());
    pool.invoke(
        worker::pool::PoolKey {
            runtime: RuntimeKind::Wasm,
            artifact,
        },
        runtime_core::RuntimeConfig {
            artifact: bytes.into(),
            limits: runtime_core::ExecutionLimits::default(),
        },
        request(),
    )
    .await
    .unwrap();
    let mut policy = WorkerPolicy::default();
    policy.defaults.memory_bytes = 65535;
    let worker = Worker::with_policy(pool, repo, policy).unwrap();
    assert!(matches!(
        worker.invoke(artifact, request()).await,
        Err(WorkerError::Runtime(RuntimeError::ResourceExhausted(
            "startup"
        )))
    ));
}

#[tokio::test]
async fn unsupported_function_references_are_an_explicit_policy_failure() {
    let source = GUEST
        .replacen(
            "(module",
            "(module (type $f (func)) (func $target (type $f)) (elem declare func $target)",
            1,
        )
        .replace(
            "i64.const 68719476740",
            "ref.func $target call_ref $f i64.const 68719476740",
        );
    let (worker, artifact, _dir) = setup(&source, None, WorkerPolicy::default()).await;
    let error = worker.invoke(artifact, request()).await.unwrap_err();
    assert_eq!(
        error.category(),
        worker::FailureCategory::FailedPrecondition
    );
    assert_eq!(
        error.public_message(),
        "FAILED_PRECONDITION: unsupported runtime feature: function references"
    );
}

#[test]
fn malformed_manifests_have_sanitized_invalid_argument_category() {
    let error = WorkerError::Artifact(artifact_core::ArtifactError::MalformedManifest);
    assert_eq!(error.category(), worker::FailureCategory::InvalidArgument);
    assert!(error.public_message().starts_with("INVALID_ARGUMENT:"));
}

#[tokio::test]
async fn invalid_operator_policy_is_rejected_before_work() {
    let mut policy = WorkerPolicy::default();
    policy.defaults.handler_fuel = policy.ceilings.handler_fuel + 1;
    assert!(matches!(
        policy.validate(),
        Err(RuntimeError::InvalidPolicy(_))
    ));
    policy.defaults.handler_fuel = 0;
    assert!(matches!(
        policy.validate(),
        Err(RuntimeError::InvalidPolicy(_))
    ));
    policy = WorkerPolicy::default();
    policy.preparation_concurrency = 0;
    assert!(policy.validate().is_err());
}

#[tokio::test]
async fn artifact_cannot_increase_worker_ceiling_and_rejection_recovers_capacity() {
    let resources = ArtifactResources {
        memory_bytes: Some(512 * 1024 * 1024),
        ..Default::default()
    };
    let (worker, artifact, _dir) = setup(GUEST, Some(resources), WorkerPolicy::default()).await;
    assert!(matches!(
        worker.invoke(artifact, request()).await,
        Err(WorkerError::Runtime(RuntimeError::Policy(_)))
    ));
    assert!(worker.available_capacity() > 0);
}

#[tokio::test]
async fn complete_request_is_bounded_before_guest_allocation() {
    let mut policy = WorkerPolicy::default();
    policy.defaults.request_bytes = prost::Message::encoded_len(&request());
    let (worker, artifact, _dir) = setup(GUEST, None, policy).await;
    let oversized = InvokeRequest {
        payload: vec![0; 4],
        ..request()
    };
    assert!(matches!(
        worker.invoke(artifact.clone(), oversized).await,
        Err(WorkerError::Runtime(RuntimeError::ResourceExhausted(
            "request"
        )))
    ));
    assert!(worker.invoke(artifact, request()).await.is_ok());
}

#[tokio::test]
async fn finite_handler_fuel_discards_failed_instances_and_recovers() {
    let source = GUEST.replace(
        "i64.const 68719476740",
        "(loop $forever br $forever) i64.const 0",
    );
    let resources = ArtifactResources {
        handler_fuel: Some(100),
        ..Default::default()
    };
    let (worker, artifact, _dir) = setup(&source, Some(resources), WorkerPolicy::default()).await;
    for _ in 0..3 {
        assert!(matches!(
            worker.invoke(artifact.clone(), request()).await,
            Err(WorkerError::Runtime(RuntimeError::ResourceExhausted(_)))
        ));
    }
    assert!(worker.available_capacity() > 0);
}
