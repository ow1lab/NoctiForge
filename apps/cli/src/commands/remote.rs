use clap::Args;

#[derive(Debug, Args)]
pub struct RemoteArgs<const REQUIRED: bool = false> {
    /// Remote artifact server endpoint; execution remains local.
    #[arg(long, env = "NOCTIFORGE_ARTIFACT_ENDPOINT", required = REQUIRED)]
    pub remote: Option<String>,
}
