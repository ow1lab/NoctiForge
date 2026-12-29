use clap::{Parser, Subcommand};

use crate::commands::{clean::CleanArgs, import::ImportArgs, invoke::InvokeArgs, push::PushArgs};

mod commands;

#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    /// Directory in which to store local artifacts.
    #[arg(long, global = true, default_value = "/var/lib/noctiforge/cli")]
    storage_path: std::path::PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Import(ImportArgs),
    Invoke(InvokeArgs),
    Push(PushArgs),
    Clean(CleanArgs),
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|err| color_eyre::eyre::eyre!("Failed to initialize logging: {err}"))?;

    match &cli.command {
        Commands::Import(args) => commands::import::run(args, &cli.storage_path).await,
        Commands::Invoke(args) => commands::invoke::run(args, &cli.storage_path).await,
        Commands::Push(args) => commands::push::run(args, &cli.storage_path).await,
        Commands::Clean(args) => commands::clean::run(args, &cli.storage_path).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn omitted_storage_path_preserves_the_default_without_opening_it() {
        let cli = Cli::try_parse_from(["noctiforge", "clean", "--dry-run"]).unwrap();
        assert_eq!(
            cli.storage_path,
            std::path::Path::new("/var/lib/noctiforge/cli")
        );
    }

    #[test]
    fn authoring_and_execution_accept_distinct_yaml_inputs() {
        let cli = Cli::try_parse_from([
            "noctiforge",
            "import",
            "function.wasm",
            "--manifest-template",
            "artifact.yaml",
        ])
        .unwrap();
        let Commands::Import(args) = cli.command else {
            panic!("expected import")
        };
        assert_eq!(
            args.manifest_template.as_deref(),
            Some(std::path::Path::new("artifact.yaml"))
        );
        let digest = artifact_core::Digest::new(b"manifest").to_string();
        let cli = Cli::try_parse_from([
            "noctiforge",
            "invoke",
            &digest,
            "{}",
            "--resource-policy",
            "worker.yaml",
        ])
        .unwrap();
        let Commands::Invoke(args) = cli.command else {
            panic!("expected invoke")
        };
        assert_eq!(
            args.resource_policy.as_deref(),
            Some(std::path::Path::new("worker.yaml"))
        );
    }

    #[test]
    fn invoke_accepts_optional_remote() {
        let digest = artifact_core::Digest::new(b"manifest").to_string();
        let cli = Cli::try_parse_from(["noctiforge", "invoke", &digest, "{}"]).unwrap();
        let Commands::Invoke(args) = cli.command else {
            panic!("expected invoke")
        };
        assert_eq!(args.payload, "{}");
        assert_eq!(
            args.remote.remote,
            std::env::var("NOCTIFORGE_ARTIFACT_ENDPOINT").ok()
        );
        let cli = Cli::try_parse_from([
            "noctiforge",
            "invoke",
            &digest,
            "{}",
            "--remote",
            "https://artifact.example.com",
        ])
        .unwrap();
        let Commands::Invoke(args) = cli.command else {
            panic!("expected invoke")
        };
        assert_eq!(
            args.remote.remote.as_deref(),
            Some("https://artifact.example.com")
        );
        let command = Cli::command();
        let invoke = command.find_subcommand("invoke").unwrap();
        let remote = invoke
            .get_arguments()
            .find(|arg| arg.get_id() == "remote")
            .unwrap();
        assert_eq!(
            remote.get_env(),
            Some(std::ffi::OsStr::new("NOCTIFORGE_ARTIFACT_ENDPOINT"))
        );
    }

    #[test]
    fn push_requires_remote() {
        let digest = artifact_core::Digest::new(b"manifest").to_string();
        let cli = Cli::try_parse_from([
            "noctiforge",
            "push",
            &digest,
            "--remote",
            "https://artifact.example.com",
        ])
        .unwrap();
        let Commands::Push(args) = cli.command else {
            panic!("expected push")
        };
        assert_eq!(
            args.remote.remote.as_deref(),
            Some("https://artifact.example.com")
        );

        let command = Cli::command();
        let push = command.find_subcommand("push").unwrap();
        let remote = push
            .get_arguments()
            .find(|arg| arg.get_id() == "remote")
            .unwrap();
        assert!(remote.is_required_set());
        assert_eq!(
            remote.get_env(),
            Some(std::ffi::OsStr::new("NOCTIFORGE_ARTIFACT_ENDPOINT"))
        );
        assert_eq!(
            Cli::try_parse_from(["noctiforge", "push", &digest]).is_ok(),
            std::env::var_os("NOCTIFORGE_ARTIFACT_ENDPOINT").is_some()
        );
    }

    #[test]
    fn clean_accepts_safety_flags() {
        for (flags, dry_run, yes) in [
            (vec![], false, false),
            (vec!["--dry-run"], true, false),
            (vec!["--yes"], false, true),
            (vec!["--dry-run", "--yes"], true, true),
        ] {
            let cli =
                Cli::try_parse_from(["noctiforge", "clean"].into_iter().chain(flags)).unwrap();
            let Commands::Clean(args) = cli.command else {
                panic!("expected clean")
            };
            assert_eq!(args.dry_run, dry_run);
            assert_eq!(args.yes, yes);
        }
        assert!(
            Cli::try_parse_from([
                "noctiforge",
                "clean",
                "--remote",
                "https://artifact.example.com"
            ])
            .is_err()
        );
    }
}
