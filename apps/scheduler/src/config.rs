use clap::Parser;
use std::net::SocketAddr;

#[derive(Debug, Parser)]
#[command(version, about = "Internal-network capacity-aware scheduler")]
pub struct Config {
    #[arg(long, default_value = "127.0.0.1:50053")]
    pub listen: SocketAddr,
    /// Independent loopback-only operational HTTP listener.
    #[arg(long, default_value = "127.0.0.1:51053")]
    pub health_listen: SocketAddr,
    #[arg(long, default_value = "15", value_parser = clap::value_parser!(u64).range(1..))]
    pub heartbeat_timeout_seconds: u64,
    #[arg(long, default_value = "5", value_parser = clap::value_parser!(u64).range(1..))]
    pub cleanup_interval_seconds: u64,
    #[arg(long, default_value = "30", value_parser = clap::value_parser!(u64).range(1..))]
    pub invocation_timeout_seconds: u64,
    #[arg(long, default_value = "30", value_parser = clap::value_parser!(u64).range(1..))]
    pub shutdown_timeout_seconds: u64,
}
