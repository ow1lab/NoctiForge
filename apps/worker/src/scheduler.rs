//! Optional scheduler connectivity; failures never terminate execution service.
use noctiforge_protocol::scheduler::{
    HeartbeatRequest, RegisterWorkerRequest, UnregisterWorkerRequest,
    scheduler_service_client::SchedulerServiceClient,
};
use std::{sync::Arc, time::Duration};
use tonic::transport::Endpoint;
use worker::worker::Worker;

pub struct Registration {
    pub endpoint: Endpoint,
    pub worker_id: String,
    pub advertise_endpoint: String,
    pub maximum: u32,
    pub interval: Duration,
}
impl Registration {
    pub async fn run(self, worker: Arc<Worker>, mut stop: tokio::sync::watch::Receiver<bool>) {
        let mut client = SchedulerServiceClient::new(self.endpoint.connect_lazy());
        let mut session: Option<String> = None;
        let mut delay = Duration::ZERO;
        let mut backoff = Duration::from_secs(1);
        let mut interval = self.interval;
        loop {
            let update = async {
                tokio::time::sleep(delay).await;
                let available_capacity = u32::try_from(worker.available_capacity())
                    .unwrap_or(self.maximum)
                    .min(self.maximum);
                if let Some(registration_id) = &session {
                    let result = tokio::time::timeout(
                        Duration::from_secs(3),
                        client.heartbeat(HeartbeatRequest {
                            worker_id: self.worker_id.clone(),
                            registration_id: registration_id.clone(),
                            available_capacity,
                        }),
                    )
                    .await;
                    match result {
                        Ok(Ok(_)) => true,
                        Ok(Err(error)) => {
                            if error.code() == tonic::Code::NotFound {
                                session = None;
                            }
                            tracing::warn!(event = "worker.heartbeat_failed", worker_id = %self.worker_id, code = ?error.code(), "Scheduler heartbeat failed");
                            false
                        }
                        Err(_) => {
                            tracing::warn!(event = "worker.heartbeat_timeout", worker_id = %self.worker_id, "Scheduler heartbeat timed out");
                            false
                        }
                    }
                } else {
                    let result = tokio::time::timeout(
                        Duration::from_secs(3),
                        client.register_worker(RegisterWorkerRequest {
                            worker_id: self.worker_id.clone(),
                            endpoint: self.advertise_endpoint.clone(),
                            runtimes: vec!["wasm".into()],
                            max_concurrency: self.maximum,
                            available_capacity,
                        }),
                    )
                    .await;
                    match result {
                        Ok(Ok(response)) => {
                            let response = response.into_inner();
                            // Negotiate a safe cadence even when the configured scheduler lease is shorter.
                            let safe = Duration::from_secs(response.heartbeat_timeout_seconds)
                                .div_f64(3.0)
                                .max(Duration::from_millis(1));
                            interval = self.interval.min(safe);
                            session = Some(response.registration_id);
                            tracing::info!(
                                worker_id = %self.worker_id,
                                event = "worker.registered",
                                max_concurrency = self.maximum,
                                heartbeat_interval_ms = interval.as_millis(),
                                "Worker registered with scheduler"
                            );
                            true
                        }
                        Ok(Err(error)) => {
                            tracing::warn!(event = "worker.registration_failed", worker_id = %self.worker_id, code = ?error.code(), "Scheduler registration failed");
                            false
                        }
                        Err(_) => {
                            tracing::warn!(event = "worker.registration_timeout", worker_id = %self.worker_id, "Scheduler registration timed out");
                            false
                        }
                    }
                }
            };
            let success = tokio::select! {
                biased;
                _ = stop.changed() => break,
                success = update => success,
            };
            if success {
                delay = interval;
                backoff = Duration::from_secs(1);
            } else {
                delay = backoff;
                backoff = backoff.saturating_mul(2).min(Duration::from_secs(30));
            }
        }
        if let Some(registration_id) = session {
            unregister(&mut client, self.worker_id, registration_id).await;
        }
    }
}

async fn unregister(
    client: &mut SchedulerServiceClient<tonic::transport::Channel>,
    worker_id: String,
    registration_id: String,
) {
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        client.unregister_worker(UnregisterWorkerRequest {
            worker_id: worker_id.clone(),
            registration_id,
        }),
    )
    .await;
    match result {
        Ok(Ok(_)) => {
            tracing::info!(event = "worker.unregistered", %worker_id, "Worker unregistered");
        }
        Ok(Err(error)) => {
            tracing::warn!(event = "worker.unregister_failed", %worker_id, code = ?error.code(), "Worker unregister failed");
        }
        Err(_) => {
            tracing::warn!(event = "worker.unregister_timeout", %worker_id, "Worker unregister timed out");
        }
    }
}
