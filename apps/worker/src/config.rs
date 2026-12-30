use std::{net::SocketAddr, path::PathBuf, time::Duration};

use clap::Parser;
use worker::config::PoolConfig;

#[derive(Debug, Parser)]
#[command(version, about = "Local-first worker gRPC server")]
pub struct Config {
    #[arg(long, default_value = "127.0.0.1:50052")]
    pub listen: SocketAddr,
    /// Independent loopback-only operational HTTP listener.
    #[arg(long, default_value = "127.0.0.1:51052")]
    pub health_listen: SocketAddr,
    #[arg(long, default_value = "/var/lib/noctiforge/artifact")]
    pub storage_path: PathBuf,
    /// Operator-owned YAML resource policy; omitted fields use safe defaults.
    #[arg(long)]
    pub resource_policy: Option<PathBuf>,
    /// Optional artifact endpoint; connected only on a local cache miss.
    #[arg(long, env = "NOCTIFORGE_ARTIFACT_ENDPOINT")]
    pub remote: Option<String>,
    #[arg(long, default_value = "30", value_parser = clap::value_parser!(u32).range(1..))]
    pub max_concurrency: u32,
    #[arg(long, default_value = "60")]
    pub max_idle_instances: usize,
    #[arg(long, default_value = "300")]
    pub idle_timeout_seconds: u64,
    #[arg(long, default_value = "30", value_parser = clap::value_parser!(u64).range(1..))]
    pub cleanup_interval_seconds: u64,
    #[arg(long, default_value = "30", value_parser = clap::value_parser!(u64).range(1..))]
    pub shutdown_timeout_seconds: u64,
    /// Optional internal scheduler endpoint.
    #[arg(long, env = "NOCTIFORGE_SCHEDULER_ENDPOINT", requires_all = ["worker_id", "advertise_endpoint"])]
    pub scheduler_endpoint: Option<String>,
    #[arg(long, requires = "scheduler_endpoint")]
    pub worker_id: Option<String>,
    /// Reachable advertised address, not the bind address.
    #[arg(long, requires = "scheduler_endpoint")]
    pub advertise_endpoint: Option<String>,
    #[arg(long, default_value = "5", value_parser = clap::value_parser!(u64).range(1..))]
    pub heartbeat_interval_seconds: u64,
}

impl Config {
    pub fn pool(&self) -> Result<PoolConfig, std::num::TryFromIntError> {
        Ok(PoolConfig {
            concurrency: usize::try_from(self.max_concurrency)?,
            max_idle_instances: self.max_idle_instances,
            idle_timeout: Duration::from_secs(self.idle_timeout_seconds),
            cleanup_interval: Duration::from_secs(self.cleanup_interval_seconds),
        })
    }
}
