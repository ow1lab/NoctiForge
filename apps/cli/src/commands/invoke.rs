use std::{io::Write, sync::Arc};

use artifact_core::Digest;
use color_eyre::eyre::{Result, eyre};
use filesystem::FilesystemRepository;
use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
use runtime_core::{Context, InvokeRequest, RuntimeKind};
use runtime_wasm::WasmEngine;
use worker::{pool::InstancePool, registry::RuntimeRegistry, worker::Worker};

pub async fn run(digest: &Digest, payload: &str) -> Result {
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

    let filesystem =
        Arc::new(FilesystemRepository::new(super::ARTIFACT_REPOSITORY_PATH.into()).await?);
    let worker = Worker::new(pool, filesystem);

    let response = worker
        .invoke(
            *digest,
            InvokeRequest {
                payload: payload.as_bytes().to_vec(),
                context: Some(Context::default()),
            },
        )
        .await?;

    match response.result {
        Some(InvocationResult::Output(output)) => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&output)?;
            stdout.flush()?;
            tracing::info!(%digest, "Invocation completed");
            Ok(())
        }
        Some(InvocationResult::Problem(problem)) => {
            Err(eyre!("{}: {}", problem.r#type, problem.details))
        }
        None => Err(eyre!("invocation returned no result")),
    }
}
