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
                            tracing::warn!(%error, "Scheduler heartbeat failed");
                            false
                        }
                        Err(_) => false,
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
                                scheduler_endpoint = %self.endpoint.uri(),
                                advertise_endpoint = %self.advertise_endpoint,
                                max_concurrency = self.maximum,
                                heartbeat_interval_ms = interval.as_millis(),
                                "Worker registered with scheduler"
                            );
                            true
                        }
                        Ok(Err(error)) => {
                            tracing::warn!(%error, "Scheduler registration failed");
                            false
                        }
                        Err(_) => false,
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
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                client.unregister_worker(UnregisterWorkerRequest {
                    worker_id: self.worker_id,
                    registration_id,
                }),
            )
            .await;
        }
    }
}
