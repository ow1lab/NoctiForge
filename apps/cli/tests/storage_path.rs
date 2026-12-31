#![allow(clippy::unwrap_used, clippy::expect_used)] // Test setup helpers, like the other process tests.

use std::{path::Path, process::Output, sync::Arc, time::Duration};

use artifact::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};
use filesystem::FilesystemRepository;
use tokio::process::Command;

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cli"));
    command
        .env_remove("NOCTIFORGE_ARTIFACT_ENDPOINT")
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    command
}

async fn output(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .expect("CLI command timed out")
        .unwrap()
}

fn successful_stdout(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn runtime_failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stdout.is_empty(),
        "failure must not print a success result"
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!stderr.is_empty(), "failure must explain itself on stderr");
    stderr
}

async fn import(root: &Path, wasm: &Path) -> String {
    let result = output(
        cli()
            .arg("--storage-path")
            .arg(root)
            .arg("import")
            .arg(wasm),
    )
    .await;
    assert!(
        !result.stderr.is_empty(),
        "import diagnostics belong on stderr"
    );
    let stdout = successful_stdout(result);
    let stdout = String::from_utf8(stdout).unwrap();
    assert_eq!(
        stdout.len(),
        65,
        "import must print only a digest and newline"
    );
    assert!(stdout.ends_with('\n'));
    assert!(
        stdout
            .trim_end()
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    stdout.trim_end().to_owned()
}

async fn invoke(root: &Path, digest: &str, remote: Option<&str>) -> Output {
    let mut command = cli();
    // Exercise the global option after the subcommand as well as before it.
    command
        .args(["invoke", digest, "{}", "--storage-path"])
        .arg(root);
    if let Some(remote) = remote {
        command.args(["--remote", remote]);
    }
    output(&mut command).await
}

fn write_wasm(directory: &Path) -> std::path::PathBuf {
    let path = directory.join("function.wasm");
    // SDK ABI response: protobuf output bytes "ok" at address 8, length 4.
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (data (i32.const 8) "\0a\02ok")
            (func (export "alloc") (param i32) (result i32) i32.const 1024)
            (func (export "dealloc") (param i32 i32))
            (func (export "run") (param i32 i32) (result i64) i64.const 34359738372)
        )"#,
    )
    .unwrap();
    std::fs::write(&path, wasm).unwrap();
    path
}

#[tokio::test]
async fn storage_path_is_documented_in_public_help() {
    for arguments in [
        vec!["--help"],
        vec!["import", "--help"],
        vec!["invoke", "--help"],
        vec!["push", "--help"],
        vec!["clean", "--help"],
    ] {
        let help =
            String::from_utf8(successful_stdout(output(cli().args(arguments)).await)).unwrap();
        assert!(help.contains("--storage-path <STORAGE_PATH>"), "{help}");
        assert!(help.contains("/var/lib/noctiforge/cli"), "{help}");
    }
    let missing_path = output(cli().arg("--storage-path")).await;
    assert_eq!(missing_path.status.code(), Some(2));
    assert_eq!(missing_path.stdout, Vec::<u8>::new());
    assert!(String::from_utf8_lossy(&missing_path.stderr).contains("--storage-path"));
}

#[tokio::test]
async fn clean_uses_only_the_selected_repository() {
    let directory = tempfile::tempdir().unwrap();
    let selected = directory.path().join("selected repository");
    let other = directory.path().join("other repository");
    for root in [&selected, &other] {
        std::fs::create_dir_all(root.join("blob")).unwrap();
        std::fs::write(root.join("blob/artifact"), b"module").unwrap();
        std::fs::write(root.join("keep.txt"), b"unrelated").unwrap();
    }
    let run_clean = |flags: &[&str]| {
        let mut command = cli();
        command
            .current_dir(directory.path())
            .args(["clean", "--storage-path", "selected repository"])
            .args(flags);
        command
    };
    let preview = successful_stdout(output(&mut run_clean(&["--dry-run"])).await);
    assert!(
        String::from_utf8(preview)
            .unwrap()
            .contains("Would remove 1 files (6 bytes)")
    );
    assert!(selected.join("blob/artifact").exists());
    let cancelled = successful_stdout(output(&mut run_clean(&[])).await);
    assert!(
        String::from_utf8(cancelled)
            .unwrap()
            .contains("Cleanup cancelled")
    );
    assert!(selected.join("blob/artifact").exists());
    let removed = successful_stdout(output(&mut run_clean(&["--yes"])).await);
    assert!(
        String::from_utf8(removed)
            .unwrap()
            .contains("Removed 1 files; reclaimed 6 bytes")
    );
    assert!(!selected.join("blob/artifact").exists());
    assert_eq!(
        std::fs::read(other.join("blob/artifact")).unwrap(),
        b"module"
    );
    for root in [&selected, &other] {
        assert_eq!(std::fs::read(root.join("keep.txt")).unwrap(), b"unrelated");
    }
}

#[tokio::test]
async fn import_invoke_and_clean_are_isolated_between_repositories() {
    let directory = tempfile::tempdir().unwrap();
    let selected = directory.path().join("selected repository");
    let other = directory.path().join("other repository");
    let wasm = write_wasm(directory.path());
    let digest = import(&selected, &wasm).await;
    assert_eq!(
        successful_stdout(invoke(&selected, &digest, None).await),
        b"ok"
    );
    assert!(!invoke(&other, &digest, None).await.status.success());
    assert_eq!(import(&other, &wasm).await, digest);

    successful_stdout(
        output(
            cli()
                .arg("--storage-path")
                .arg(&selected)
                .args(["clean", "--dry-run"]),
        )
        .await,
    );
    assert_eq!(
        successful_stdout(invoke(&selected, &digest, None).await),
        b"ok"
    );
    successful_stdout(
        output(
            cli()
                .args(["clean", "--yes", "--storage-path"])
                .arg(&selected),
        )
        .await,
    );
    assert!(!invoke(&selected, &digest, None).await.status.success());
    assert_eq!(
        successful_stdout(invoke(&other, &digest, None).await),
        b"ok"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_publishes_from_selected_repository_and_invoke_caches_in_selected_repository() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let empty = directory.path().join("empty");
    let cache = directory.path().join("cache");
    let server_repository = FilesystemRepository::new(directory.path().join("server"))
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    // JoinSet aborts the real server if an assertion fails, too.
    let mut server = tokio::task::JoinSet::new();
    server.spawn(async move {
        tonic::transport::Server::builder()
            .add_service(ArtifactServiceServer::new(Artifact::new(Arc::new(
                server_repository,
            ))))
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = shutdown_rx.await;
                },
            )
            .await
            .unwrap();
    });
    let digest = import(&source, &write_wasm(directory.path())).await;
    let push = |root: &Path| {
        let mut command = cli();
        command
            .args(["push", &digest, "--remote", &endpoint, "--storage-path"])
            .arg(root);
        command
    };
    runtime_failure(&output(&mut push(&empty)).await);
    let pushed = output(&mut push(&source)).await;
    assert!(
        !pushed.stderr.is_empty(),
        "push diagnostics belong on stderr"
    );
    assert_eq!(successful_stdout(pushed), format!("{digest}\n").as_bytes());
    assert_eq!(
        successful_stdout(invoke(&cache, &digest, Some(&endpoint)).await),
        b"ok"
    );
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // A transport failure must not look like a confirmed remote publication.
    runtime_failure(&output(&mut push(&source)).await);
    assert_eq!(
        successful_stdout(invoke(&cache, &digest, None).await),
        b"ok"
    );
    runtime_failure(&invoke(&empty, &digest, None).await);
}

#[tokio::test]
async fn input_failures_identify_the_path_on_stderr_without_a_success_result() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repository");
    let missing = directory.path().join("missing input with spaces.wasm");
    let wasm = write_wasm(directory.path());
    let digest = "0".repeat(64);
    for arguments in [
        vec!["import".to_owned(), missing.display().to_string()],
        vec![
            "import".to_owned(),
            wasm.display().to_string(),
            "--manifest-template".to_owned(),
            missing.display().to_string(),
        ],
        vec![
            "invoke".to_owned(),
            digest.clone(),
            "{}".to_owned(),
            "--resource-policy".to_owned(),
            missing.display().to_string(),
        ],
    ] {
        let result = output(
            cli()
                .env("RUST_LOG", "off")
                .arg("--storage-path")
                .arg(&root)
                .args(arguments),
        )
        .await;
        let stderr = runtime_failure(&result);
        assert!(stderr.contains(&missing.display().to_string()), "{stderr}");
    }

    let malformed = directory.path().join("malformed configuration.yaml");
    std::fs::write(&malformed, "[invalid: yaml").unwrap();
    for arguments in [
        vec![
            "import".to_owned(),
            wasm.display().to_string(),
            "--manifest-template".to_owned(),
            malformed.display().to_string(),
        ],
        vec![
            "invoke".to_owned(),
            digest,
            "{}".to_owned(),
            "--resource-policy".to_owned(),
            malformed.display().to_string(),
        ],
    ] {
        let result = output(
            cli()
                .env("RUST_LOG", "off")
                .arg("--storage-path")
                .arg(&root)
                .args(arguments),
        )
        .await;
        let stderr = runtime_failure(&result);
        assert!(
            stderr.contains(&malformed.display().to_string()),
            "{stderr}"
        );
    }
}
