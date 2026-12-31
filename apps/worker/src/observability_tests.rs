use super::*;
use noctiforge_protocol::worker::worker_service_server::WorkerService;
use std::{io::Write, sync::Mutex};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn missing_or_invalid_id_is_rejected_before_artifact_access() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().join("absent"))
            .await
            .unwrap(),
    );
    let worker = worker(repository, 1);
    let service = crate::service::Service::new(Arc::clone(&worker));
    for id in [
        None,
        Some(""),
        Some("not-a-uuid"),
        Some("0123456789abcdef0123456789abcdef"),
    ] {
        let invocation = Invocation {
            context: id.map(|id| runtime_core::Context {
                invocation_id: id.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let error = worker
            .invoke(Digest::new(b"missing"), invocation.clone())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            worker::error::WorkerError::InvalidInvocationId
        ));
        let status = service
            .invoke(tonic::Request::new(InvokeRequest {
                digest: Digest::new(b"missing").to_string(),
                invocation: Some(invocation),
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
        // Repository open creates coordination state, but no artifact database.
        assert!(!root.path().join("absent/publication").exists());
        assert_eq!(worker.available_capacity(), 1);
    }
}

// A real gRPC artifact hop verifies metadata transport and safe JSON records.
// This is the only test in this binary that installs a global subscriber, so
// tonic's internally spawned transport tasks are observed as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_and_remote_artifact_logs_share_id_and_safe_failure_categories() {
    use artifact::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};
    let capture = Capture::default();
    tracing::subscriber::set_global_default(noctiforge_observability::subscriber(
        "test-core",
        capture.clone(),
    ))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let remote = Arc::new(
        FilesystemRepository::new(root.path().join("remote"))
            .await
            .unwrap(),
    );
    let digest = artifact(
        remote.as_ref(),
        InvocationResult::Output(b"PRIVATE-RESULT".to_vec()),
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop_remote, stopped) = oneshot::channel();
    let remote_task = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(ArtifactServiceServer::new(Artifact::new(remote)))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let local = Arc::new(
        FilesystemRepository::new(root.path().join("cache"))
            .await
            .unwrap(),
    );
    let resolver = Arc::new(ArtifactResolver::new(
        local,
        Some(Arc::new(RemoteRepository::new(endpoint))),
    ));
    let worker = worker(resolver, 1);
    let mut request = invocation();
    let id = request.context.as_ref().unwrap().invocation_id.clone();
    request.payload = b"PRIVATE-PAYLOAD".to_vec();
    request
        .context
        .as_mut()
        .unwrap()
        .values
        .insert("authorization".into(), "PRIVATE-CREDENTIAL".into());
    let response = worker.invoke(digest, request).await.unwrap();
    assert_eq!(
        response.result,
        Some(InvocationResult::Output(b"PRIVATE-RESULT".to_vec()))
    );
    stop_remote.send(()).unwrap();
    remote_task.await.unwrap();
    let failure_id = noctiforge_observability::new_id();
    noctiforge_observability::scope(failure_id.clone(), async {
        let error = worker::error::WorkerError::Artifact(artifact_core::ArtifactError::Remote(
            "PRIVATE-UPSTREAM".into(),
        ));
        let status = crate::error::status(&error);
        assert_eq!(status.code(), tonic::Code::Unavailable);
    })
    .await;
    worker.shutdown().await;
    let bytes = capture.0.lock().unwrap().clone();
    let text = String::from_utf8(bytes).unwrap();
    for secret in [
        "PRIVATE-PAYLOAD",
        "PRIVATE-RESULT",
        "PRIVATE-CREDENTIAL",
        "PRIVATE-UPSTREAM",
    ] {
        assert!(!text.contains(secret), "leaked {secret}");
    }
    assert_correlated_operations(&text, &id, &failure_id);
}

fn assert_correlated_operations(text: &str, id: &str, failure_id: &str) {
    let records: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let invocation_records: Vec<_> = records
        .iter()
        .filter(|record| record["invocation_id"] == id)
        .collect();
    for operation in [
        "worker.execute",
        "artifact.resolve",
        "artifact.get_manifest",
        "artifact.get_blob",
    ] {
        assert!(
            invocation_records
                .iter()
                .any(|record| record["operation"] == operation && record["outcome"] == "success"),
            "missing {operation}: {text}"
        );
    }
    assert!(
        invocation_records
            .iter()
            .all(|record| record["log_kind"] == "system")
    );
    assert!(
        records
            .iter()
            .any(|record| record["invocation_id"] == failure_id
                && record["category"] == "Unavailable")
    );
}
