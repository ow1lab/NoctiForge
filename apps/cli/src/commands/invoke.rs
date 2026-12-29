use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use artifact_core::{ArtifactRepository, ArtifactResolver, Digest};
use artifact_remote::RemoteRepository;
use clap::Args;
use color_eyre::eyre::{Result, eyre};
use filesystem::FilesystemRepository;
use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
use runtime_core::{Context, InvokeRequest, RuntimeKind};
use runtime_wasm::WasmEngine;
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
    let digest = &args.digest;
    let started = std::time::Instant::now();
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
        worker::WorkerPolicy::from_yaml(&tokio::fs::read_to_string(path).await?)
            .map_err(|error| eyre!(error.public_message()))?
    } else {
        worker::WorkerPolicy::default()
    };
    let worker = Worker::with_policy(pool, resolver, policy)
        .map_err(|error| eyre!(error.public_message()))?;

    let response = worker
        .invoke(
            *digest,
            InvokeRequest {
                payload: args.payload.as_bytes().to_vec(),
                context: Some(Context::default()),
            },
        )
        .await
        .map_err(|error| {
            tracing::warn!(category = ?error.category(), "Worker invocation failed");
            eyre!(error.public_message())
        })?;

    match response.result {
        Some(InvocationResult::Output(output)) => {
            let mut stdout = io::stdout().lock();
            let terminal = stdout.is_terminal();
            write_output(&mut stdout, &output, terminal)?;
            tracing::info!(%digest, elapsed_ms = started.elapsed().as_millis(), "Invocation completed");
            Ok(())
        }
        Some(InvocationResult::Problem(problem)) => {
            tracing::warn!(%digest, elapsed_ms = started.elapsed().as_millis(), "Artifact returned a problem response");
            Err(eyre!("{}: {}", problem.r#type, problem.details))
        }
        None => {
            tracing::warn!(%digest, "Invocation returned no result");
            Err(eyre!("invocation returned no result"))
        }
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
