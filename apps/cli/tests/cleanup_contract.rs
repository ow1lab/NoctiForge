#![allow(clippy::unwrap_used, clippy::expect_used)] // Process-test setup and assertions.

use std::{path::Path, process::Stdio, time::Duration};

use filesystem::FilesystemRepository;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

fn clean(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cli"));
    command
        .env_remove("NOCTIFORGE_ARTIFACT_ENDPOINT")
        .env("RUST_LOG", "off")
        .args(["clean", "--storage-path"])
        .arg(root)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

#[tokio::test]
async fn active_repository_refuses_cleanup_but_allows_an_explicit_preview() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("local repository");
    let repository = FilesystemRepository::new(root.clone()).await.unwrap();
    repository.initialize().await.unwrap();
    // Prove scope protection alongside the real transactional store.
    std::fs::write(root.join("keep.txt"), b"unmanaged").unwrap();
    let database = root.join("publication/artifacts.sqlite3");
    let original = std::fs::read(&database).unwrap();

    let preview = tokio::time::timeout(
        Duration::from_secs(20),
        clean(&root).arg("--dry-run").output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(preview.status.success(), "{:?}", preview.stderr);
    let stdout = String::from_utf8(preview.stdout).unwrap();
    assert!(stdout.contains("Would remove"), "{stdout}");
    assert!(stdout.contains("exclusive access"), "{stdout}");
    assert!(stdout.contains("may fail"), "{stdout}");

    let refused = tokio::time::timeout(Duration::from_secs(20), clean(&root).arg("--yes").output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("in use"), "{stderr}");
    assert!(stderr.contains(&root.display().to_string()), "{stderr}");
    assert!(!String::from_utf8_lossy(&refused.stdout).contains("Removed"));
    assert_eq!(std::fs::read(&database).unwrap(), original);

    drop(repository);
    let removed = tokio::time::timeout(Duration::from_secs(20), clean(&root).arg("--yes").output())
        .await
        .unwrap()
        .unwrap();
    assert!(removed.status.success(), "{:?}", removed.stderr);
    assert!(!database.exists());
    assert_eq!(std::fs::read(root.join("keep.txt")).unwrap(), b"unmanaged");
    let reopened = FilesystemRepository::new(root).await.unwrap();
    reopened.initialize().await.unwrap();
}

#[tokio::test]
async fn active_empty_repository_also_refuses_destructive_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("empty repository");
    let _repository = FilesystemRepository::new(root.clone()).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(20), clean(&root).arg("--yes").output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("in use"));
}

#[tokio::test]
async fn repository_opened_during_confirmation_prevents_deletion() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repository");
        let repository = FilesystemRepository::new(root.clone()).await.unwrap();
        repository.initialize().await.unwrap();
        drop(repository);
        let database = root.join("publication/artifacts.sqlite3");
        let mut child = clean(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut prompt = Vec::new();
        while !prompt.ends_with(b"[y/N] ") {
            let byte = stdout
                .read_u8()
                .await
                .expect("CLI exited before confirmation");
            prompt.push(byte);
        }
        // Opening must succeed while the CLI is waiting for human input.
        let repository = FilesystemRepository::new(root.clone()).await.unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"yes\n")
            .await
            .unwrap();
        let result = child.wait_with_output().await.unwrap();
        assert_eq!(result.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("in use"), "{stderr}");
        assert!(database.exists());
        drop(repository);
    })
    .await
    .expect("confirmation race test timed out");
}

#[tokio::test]
async fn cleaning_a_missing_repository_never_creates_it() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("absent");
    for flag in ["--dry-run", "--yes"] {
        let result = tokio::time::timeout(Duration::from_secs(20), clean(&root).arg(flag).output())
            .await
            .unwrap()
            .unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
        assert!(!root.exists());
    }
}
