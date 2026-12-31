use std::{
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

use clap::Args;
use color_eyre::eyre::Result;
use filesystem::LocalCleanup;

#[derive(Debug, Args)]
pub struct CleanArgs {
    /// Show the number and size of local files without removing them.
    #[arg(long)]
    pub dry_run: bool,

    /// Skip confirmation before deleting local artifacts.
    #[arg(long)]
    pub yes: bool,
}

pub async fn run(args: &CleanArgs, storage_path: &Path) -> Result<()> {
    let dry_run = args.dry_run;
    let yes = args.yes;
    let storage_path = storage_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let stdin = io::stdin();
        let stdout = io::stdout();
        clean_at(
            storage_path,
            dry_run,
            yes,
            &mut stdin.lock(),
            &mut stdout.lock(),
        )
    })
    .await??;
    Ok(())
}

fn clean_at(
    root: PathBuf,
    dry_run: bool,
    yes: bool,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<()> {
    writeln!(
        output,
        "Warning: locally imported artifacts that have not been pushed remotely may be permanently lost."
    )?;
    tracing::info!(path = %root.display(), dry_run, "Preparing local artifact cleanup");
    let cleanup = LocalCleanup::new(root);
    let preview = cleanup.clean(true)?;
    if dry_run {
        tracing::info!(
            files = preview.files,
            bytes = preview.bytes,
            "Dry run completed; no artifacts deleted"
        );
        writeln!(
            output,
            "Would remove {} files ({} bytes) from local blob/, manifest/, and publication/ storage. No files deleted.",
            preview.files, preview.bytes
        )?;
        writeln!(
            output,
            "Preview only: counts may change during repository use. Destructive cleanup requires exclusive access and may fail if the repository is in use."
        )?;
        return Ok(());
    }
    if preview.files == 0 {
        // Check coordination, but never delete files that might have appeared
        // since this empty preview without first asking for confirmation.
        cleanup.check_idle()?;
        tracing::info!("No local artifacts to remove");
        writeln!(output, "Removed 0 files; reclaimed 0 bytes.")?;
        return Ok(());
    }
    if !yes {
        tracing::debug!(
            files = preview.files,
            bytes = preview.bytes,
            "Waiting for cleanup confirmation"
        );
        write!(
            output,
            "Remove {} local files ({} bytes)? [y/N] ",
            preview.files, preview.bytes
        )?;
        output.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            tracing::info!("Local artifact cleanup cancelled");
            writeln!(output, "Cleanup cancelled. No files deleted.")?;
            return Ok(());
        }
    }
    tracing::info!(
        files = preview.files,
        bytes = preview.bytes,
        "Removing local artifacts"
    );
    let report = cleanup.clean(false)?;
    writeln!(
        output,
        "Removed {} files; reclaimed {} bytes (logical file size).",
        report.files, report.bytes
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_dry_run_and_yes() {
        for (dry_run, yes, answer, deleted) in [
            (true, false, "", false),
            (true, true, "", false),
            (false, false, "n\n", false),
            (false, false, "", false),
            (false, false, "yes\n", true),
            (false, true, "", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("blob")).unwrap();
            let blob = dir.path().join("blob/file");
            std::fs::write(&blob, b"module").unwrap();
            let mut output = Vec::new();
            clean_at(
                dir.path().into(),
                dry_run,
                yes,
                &mut answer.as_bytes(),
                &mut output,
            )
            .unwrap();
            assert_eq!(blob.exists(), !deleted);
            let output = String::from_utf8(output).unwrap();
            assert!(output.contains("permanently lost"));
            if dry_run {
                assert!(output.contains("Would remove 1 files (6 bytes)"));
            } else if deleted {
                assert!(output.contains("Removed 1 files; reclaimed 6 bytes"));
            } else {
                assert!(output.contains("cancelled"));
            }
        }
    }

    #[test]
    fn missing_repository_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("missing");
        let mut output = Vec::new();
        clean_at(root.clone(), false, false, &mut &b""[..], &mut output).unwrap();
        assert!(!root.exists());
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("Removed 0 files")
        );
    }
}
