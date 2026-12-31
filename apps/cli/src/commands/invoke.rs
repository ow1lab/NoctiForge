use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use artifact_core::{ArtifactRepository, ArtifactResolver, Digest};
use artifact_remote::RemoteRepository;
use clap::Args;
use color_eyre::eyre::{Result, WrapErr, eyre};
use filesystem::FilesystemRepository;
use noctiforge_observability::{Operation, new_id, scope};
use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
use runtime_core::{Context, InvokeRequest, RuntimeKind};
use runtime_wasm::WasmEngine;
use tracing::Instrument;
use worker::{pool::InstancePool, registry::RuntimeRegistry, worker::Worker};

#[derive(Debug, Args)]
pub struct InvokeArgs {
    pub digest: Digest,
    pub payload: String,
    /// Operator-owned YAML resource policy; omitted fields use safe defaults.
    #[arg(long)]
    pub resource_policy: Option<PathBuf>,

    #[command(flatten)]
    pub remote: super::remote::RemoteArgs,
}

pub async fn run(args: &InvokeArgs, storage_path: &Path) -> Result {
    let invocation_id = new_id();
    scope(invocation_id.clone(), async {
        let span = tracing::info_span!("cli_invoke", artifact_digest = %args.digest);
        async {
            let mut operation = Operation::new("cli_invoke");
            let result = run_scoped(args, storage_path, invocation_id).await;
            operation.finish(if result.is_ok() { "success" } else { "failure" });
            result
        }
        .instrument(span)
        .await
    })
    .await
}

async fn run_scoped(args: &InvokeArgs, storage_path: &Path, invocation_id: String) -> Result {
    let digest = &args.digest;
    tracing::info!(%digest, "Invoking artifact");
    let mut runtimes = RuntimeRegistry::default();
    runtimes.register(RuntimeKind::Wasm, WasmEngine::default());

    let pool = InstancePool::new(
        Arc::new(runtimes),
        worker::config::PoolConfig {
            concurrency: 1,
            max_idle_instances: 1,
            ..Default::default()
        },
    );

    let filesystem = Arc::new(FilesystemRepository::new(storage_path.to_path_buf()).await?);
    let remote = args
        .remote
        .remote
        .as_ref()
        .map(|endpoint| -> Arc<dyn ArtifactRepository> {
            Arc::new(RemoteRepository::new(endpoint.clone()))
        });
    tracing::debug!(
        remote_enabled = remote.is_some(),
        "Configured local-first artifact resolution"
    );
    let resolver = Arc::new(ArtifactResolver::new(filesystem, remote));
    let policy = if let Some(path) = &args.resource_policy {
        let content = tokio::fs::read_to_string(path)
            .await
            .wrap_err_with(|| format!("Failed to read resource policy '{}'", path.display()))?;
        worker::WorkerPolicy::from_yaml(&content).map_err(|error| {
            eyre!(
                "Invalid resource policy '{}': {}",
                path.display(),
                error.public_message()
            )
        })?
    } else {
        worker::WorkerPolicy::default()
    };
    let worker = Worker::with_policy(pool, resolver, policy)
        .map_err(|error| eyre!(error.public_message()))?;

    let response = worker
        .invoke(*digest, invocation_request(&args.payload, invocation_id))
        .await
        .map_err(|error| {
            tracing::warn!(category = ?error.category(), "Worker invocation failed");
            eyre!(error.public_message())
        })?;

    write_response(response.result)
}

fn write_response(result: Option<InvocationResult>) -> Result {
    match result {
        Some(InvocationResult::Output(output)) => {
            let mut stdout = io::stdout().lock();
            let terminal = stdout.is_terminal();
            write_output(&mut stdout, &output, terminal)?;
            Ok(())
        }
        Some(InvocationResult::Problem(_)) => {
            tracing::warn!("Artifact returned a problem response");
            Err(eyre!("artifact returned a problem response"))
        }
        None => {
            tracing::warn!("Invocation returned no result");
            Err(eyre!("invocation returned no result"))
        }
    }
}

fn invocation_request(payload: &str, invocation_id: String) -> InvokeRequest {
    InvokeRequest {
        payload: payload.as_bytes().to_vec(),
        context: Some(Context {
            invocation_id,
            ..Context::default()
        }),
    }
}

fn write_output(stdout: &mut impl Write, output: &[u8], terminal: bool) -> io::Result<()> {
    stdout.write_all(output)?;
    // Separate terminal output from subsequent stderr logs and the shell prompt.
    // Preserve the exact artifact response when piped or redirected.
    if terminal && !output.is_empty() && !output.ends_with(b"\n") {
        stdout.write_all(b"\n")?;
    }
    stdout.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct LogCapture(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for LogCapture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    #[allow(clippy::panic_in_result_fn)] // Assertions are intentional in this capture test.
    async fn cli_scopes_setup_and_worker_failure_with_one_generated_id() -> Result {
        let capture = LogCapture::default();
        let _subscriber = tracing::subscriber::set_default(noctiforge_observability::subscriber(
            "cli",
            capture.clone(),
        ));
        let directory = tempfile::tempdir()?;
        let args = InvokeArgs {
            digest: Digest::new(b"missing"),
            payload: "secret-cli-payload".into(),
            resource_policy: None,
            remote: super::super::remote::RemoteArgs { remote: None },
        };
        assert!(run(&args, directory.path()).await.is_err());
        let logs = String::from_utf8(
            capture
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )?;
        let records = logs
            .lines()
            .map(serde_yaml::from_str::<serde_yaml::Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let first = records
            .first()
            .ok_or_else(|| eyre!("missing invocation logs"))?;
        let id = first
            .get("invocation_id")
            .and_then(serde_yaml::Value::as_str)
            .ok_or_else(|| eyre!("missing invocation ID"))?;
        assert!(noctiforge_observability::validate_id(id));
        for record in &records {
            assert_eq!(
                record
                    .get("invocation_id")
                    .and_then(serde_yaml::Value::as_str),
                Some(id)
            );
            assert_eq!(
                record.get("component").and_then(serde_yaml::Value::as_str),
                Some("cli")
            );
            assert_eq!(
                record.get("log_kind").and_then(serde_yaml::Value::as_str),
                Some("system")
            );
        }
        assert!(logs.contains("Worker invocation started"), "{logs}");
        assert!(!logs.contains("secret-cli-payload"), "{logs}");
        assert!(records.iter().any(|record| {
            record.get("operation").and_then(serde_yaml::Value::as_str) == Some("cli_invoke")
                && record.get("outcome").and_then(serde_yaml::Value::as_str) == Some("failure")
                && record
                    .get("duration_ms")
                    .and_then(serde_yaml::Value::as_f64)
                    .is_some()
        }));
        Ok(())
    }

    #[test]
    fn guest_problem_type_and_details_are_not_public_errors() {
        let error = write_response(Some(InvocationResult::Problem(
            noctiforge_protocol::invocation::Problem {
                r#type: "secret-problem-type".into(),
                details: "secret-problem-details".into(),
            },
        )))
        .unwrap_err();
        assert_eq!(error.to_string(), "artifact returned a problem response");
    }

    #[test]
    fn cli_generated_invocation_id_is_preserved_in_worker_request() {
        let invocation_id = new_id();
        let request = invocation_request("payload", invocation_id.clone());
        let context = request.context.unwrap();
        assert!(noctiforge_observability::validate_id(
            &context.invocation_id
        ));
        assert_eq!(context.invocation_id, invocation_id);
        assert!(context.values.is_empty());
        assert_eq!(request.payload, b"payload");
    }

    #[test]
    fn terminal_output_gets_a_newline_only_when_needed() {
        for (response, expected) in [
            (
                b"{\"msg\":\"Hello ow1\"}".as_slice(),
                b"{\"msg\":\"Hello ow1\"}\n".as_slice(),
            ),
            (b"already terminated\n", b"already terminated\n"),
            (b"", b""),
        ] {
            let mut output = Vec::new();
            write_output(&mut output, response, true).unwrap();
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn redirected_output_preserves_exact_response_bytes() {
        for response in [
            b"{\"msg\":\"Hello ow1\"}".as_slice(),
            b"\x00\xff",
            b"",
            b"line\n",
        ] {
            let mut output = Vec::new();
            write_output(&mut output, response, false).unwrap();
            assert_eq!(output, response);
        }
    }
}
