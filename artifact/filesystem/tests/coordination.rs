use std::{
    fs,
    io::{self, BufRead, Write},
    process::{Command, Stdio},
    time::Duration,
};

use rustix::fs::{FlockOperation, flock};

use artifact_core::ArtifactRepository;
use filesystem::{FilesystemRepository, LocalCleanup};

#[tokio::test]
async fn cleanup_refuses_all_open_repository_handles_but_allows_preview() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repository");
    let first = FilesystemRepository::new(root.clone()).await.unwrap();
    let second = FilesystemRepository::new(root.clone()).await.unwrap();
    let (digest, _) = first.put_blob(b"artifact".as_slice().into()).await.unwrap();
    let cleanup = LocalCleanup::new(root.clone());
    let preview = cleanup.clean(true).unwrap();
    assert!(preview.files > 0);
    let error = cleanup.clean(false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(error.to_string().contains("in use"));
    assert!(error.to_string().contains(&root.display().to_string()));
    assert_eq!(
        second.get_blob(&digest).await.unwrap().as_ref(),
        b"artifact"
    );
    drop(first);
    assert_eq!(
        cleanup.clean(false).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(second);
    assert_eq!(cleanup.clean(false).unwrap(), preview);
    assert!(root.is_dir());
    assert!(root.join(".repository.lock").is_file());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    let reopened = FilesystemRepository::new(root).await.unwrap();
    assert!(reopened.get_blob(&digest).await.is_err());
}

#[tokio::test]
async fn idle_check_is_noncreating_nondestructive_and_refuses_empty_active_repositories() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repository");
    let cleanup = LocalCleanup::new(root.clone());
    cleanup.check_idle().unwrap();
    assert!(!root.exists());
    let repository = FilesystemRepository::new(root.clone()).await.unwrap();
    assert_eq!(cleanup.clean(true).unwrap().files, 0);
    assert_eq!(
        cleanup.check_idle().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let (digest, _) = repository
        .put_blob(b"keep".as_slice().into())
        .await
        .unwrap();
    drop(repository);
    let preview = cleanup.clean(true).unwrap();
    cleanup.check_idle().unwrap();
    assert_eq!(cleanup.clean(true).unwrap(), preview);
    let repository = FilesystemRepository::new(root).await.unwrap();
    assert_eq!(
        repository.get_blob(&digest).await.unwrap().as_ref(),
        b"keep"
    );
}

#[tokio::test]
async fn idle_check_after_an_empty_preview_preserves_later_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repository");
    let cleanup = LocalCleanup::new(root.clone());
    assert_eq!(cleanup.clean(true).unwrap().files, 0);

    // Another user completes a write after the CLI's empty preview, before its
    // idle check. No deletion was confirmed, so this check must preserve it.
    let repository = FilesystemRepository::new(root.clone()).await.unwrap();
    let (digest, _) = repository
        .put_blob(b"later artifact".as_slice().into())
        .await
        .unwrap();
    drop(repository);
    cleanup.check_idle().unwrap();

    let repository = FilesystemRepository::new(root).await.unwrap();
    assert_eq!(
        repository.get_blob(&digest).await.unwrap().as_ref(),
        b"later artifact"
    );
}

// A subprocess holds either a public repository handle or the exclusive lock
// used by cleanup. The readiness handshake makes both contention directions
// deterministic without depending on directory size or scheduler timing.
#[test]
fn coordination_child() {
    let Some(root) = std::env::var_os("NOCTIFORGE_COORDINATION_TEST_ROOT") else {
        return;
    };
    let mode = std::env::var("NOCTIFORGE_COORDINATION_TEST_MODE").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let (repository, exclusive) = if mode == "repository" {
        (
            Some(
                runtime
                    .block_on(FilesystemRepository::new(root.into()))
                    .unwrap(),
            ),
            None,
        )
    } else {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(std::path::Path::new(&root).join(".repository.lock"))
            .unwrap();
        flock(&file, FlockOperation::NonBlockingLockExclusive).unwrap();
        (None, Some(file))
    };
    println!("coordination ready");
    io::stdout().flush().unwrap();
    let mut release = String::new();
    io::stdin().read_line(&mut release).unwrap();
    drop(exclusive);
    drop(repository);
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[allow(clippy::unwrap_used)] // Test-only subprocess setup, like the other process tests.
fn lock_in_child(root: &std::path::Path, mode: &str) -> ChildGuard {
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "coordination_child", "--nocapture"])
            .env("NOCTIFORGE_COORDINATION_TEST_ROOT", root)
            .env("NOCTIFORGE_COORDINATION_TEST_MODE", mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = io::BufReader::new(child.0.stdout.take().unwrap());
    let (ready, received) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        loop {
            let mut line = String::new();
            if output.read_line(&mut line).unwrap() == 0 {
                return;
            }
            if line.trim() == "coordination ready" {
                let _ = ready.send(());
                return;
            }
        }
    });
    // ChildGuard kills and reaps the process even if readiness times out.
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    reader.join().unwrap();
    child
}

#[tokio::test]
async fn cross_process_repository_users_and_cleanup_exclude_each_other() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repository with spaces");
    let cleanup = LocalCleanup::new(root.clone());
    let repository_process = lock_in_child(&root, "repository");
    assert_eq!(
        cleanup.clean(false).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(cleanup.clean(true).unwrap().files, 0);
    drop(repository_process);
    cleanup.clean(false).unwrap();

    let cleanup_process = lock_in_child(&root, "cleanup");
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        FilesystemRepository::new(root.clone()),
    )
    .await
    .unwrap();
    let error = result.err().expect("repository must refuse active cleanup");
    assert!(error.to_string().contains("cleanup"));
    assert!(error.to_string().contains(&root.display().to_string()));
    assert_eq!(
        cleanup.clean(false).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(cleanup_process);
    let repository = FilesystemRepository::new(root).await.unwrap();
    repository.initialize().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn coordination_file_symlinks_and_hardlinks_are_rejected_without_touching_targets() {
    use std::os::unix::fs::symlink;

    for symbolic in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repository");
        fs::create_dir_all(root.join("blob")).unwrap();
        fs::write(root.join("blob/keep"), b"artifact").unwrap();
        let outside = directory.path().join("outside");
        fs::write(&outside, b"unrelated").unwrap();
        if symbolic {
            symlink(&outside, root.join(".repository.lock")).unwrap();
        } else {
            fs::hard_link(&outside, root.join(".repository.lock")).unwrap();
        }
        let cleanup = LocalCleanup::new(root.clone());
        assert_eq!(cleanup.clean(true).unwrap().files, 1);
        assert!(cleanup.clean(false).is_err());
        assert!(FilesystemRepository::new(root.clone()).await.is_err());
        assert_eq!(fs::read(root.join("blob/keep")).unwrap(), b"artifact");
        assert_eq!(fs::read(outside).unwrap(), b"unrelated");
    }
}
