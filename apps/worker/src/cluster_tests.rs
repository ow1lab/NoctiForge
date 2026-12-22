#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::tests::{artifact, worker};
use noctiforge_protocol::{
    invocation::{InvokeRequest as Invocation, invoke_response::Result as Output},
    scheduler::{
        InvokeRequest, scheduler_service_client::SchedulerServiceClient,
        scheduler_service_server::SchedulerServiceServer,
    },
};
use noctiforge_scheduler::service::{Service, Workers};
use tokio::sync::oneshot;

async fn wait_for_two(registry: &Arc<Workers>) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(first) = registry.reserve(None)
                && let Ok(second) = registry.reserve(None)
            {
                assert_ne!(first.id, second.id);
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

fn start_scheduler(
    listener: tokio::net::TcpListener,
    registry: Arc<Workers>,
) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(SchedulerServiceServer::new(Service {
                registry,
                heartbeat_timeout: Duration::from_secs(2),
                invocation_timeout: Duration::from_secs(3),
            }))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    (stop, task)
}

#[tokio::test]
async fn real_cluster_recovers_after_scheduler_restart() {
    let temporary = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(temporary.path().join("artifacts"))
            .await
            .unwrap(),
    );
    let digest = artifact(repository.as_ref(), Output::Output(b"cluster".to_vec())).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let endpoint = format!("http://{address}");
    let registry = Workers::new(Duration::from_secs(2));
    let (stop_scheduler, server) = start_scheduler(listener, Arc::clone(&registry));
    let mut servers = Vec::new();
    let mut registrations = Vec::new();
    let mut stops = Vec::new();
    for id in ["worker-a", "worker-b"] {
        let worker = worker(repository.clone(), 1);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let advertised = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::watch::channel(false);
        registrations.push(tokio::spawn(
            scheduler::Registration {
                endpoint: tonic::transport::Endpoint::from_shared(endpoint.clone()).unwrap(),
                worker_id: id.into(),
                advertise_endpoint: advertised,
                maximum: 1,
                interval: Duration::from_millis(50),
            }
            .run(Arc::clone(&worker), stopped),
        ));
        let (shutdown, shutdown_rx) = oneshot::channel();
        servers.push(tokio::spawn(serve(
            listener,
            worker,
            Duration::from_secs(1),
            Duration::from_secs(2),
            async {
                let _ = shutdown_rx.await;
            },
        )));
        stops.push((stop, shutdown));
    }
    wait_for_two(&registry).await;
    let mut client = SchedulerServiceClient::connect(endpoint.clone())
        .await
        .unwrap();
    for _ in 0..4 {
        let response = client
            .invoke(InvokeRequest {
                digest: digest.to_string(),
                invocation: Some(Invocation::default()),
            })
            .await
            .unwrap();
        assert_eq!(
            response.into_inner().result,
            Some(Output::Output(b"cluster".to_vec()))
        );
    }
    // Lose all registrations and connections, as on a process restart.
    let _ = stop_scheduler.send(());
    server.await.unwrap();
    let restarted = Workers::new(Duration::from_secs(2));
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let (stop_scheduler, server) = start_scheduler(listener, Arc::clone(&restarted));
    wait_for_two(&restarted).await;
    let mut client = SchedulerServiceClient::connect(endpoint).await.unwrap();
    assert_eq!(
        client
            .invoke(InvokeRequest {
                digest: digest.to_string(),
                invocation: Some(Invocation::default())
            })
            .await
            .unwrap()
            .into_inner()
            .result,
        Some(Output::Output(b"cluster".to_vec()))
    );
    for (stop, shutdown) in stops {
        stop.send_replace(true);
        let _ = shutdown.send(());
    }
    for registration in registrations {
        registration.await.unwrap();
    }
    assert!(restarted.reserve(None).is_err());
    for worker in servers {
        worker.await.unwrap().unwrap();
    }
    let _ = stop_scheduler.send(());
    server.await.unwrap();
}
