"""Native distributed invocation check consuming exact Core release candidates."""

import argparse
import base64
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import subprocess
import tarfile
import tempfile
import time
import uuid
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for service in ("artifact", "scheduler", "worker"):
        parser.add_argument(f"--{service}-image", type=Path, required=True)
    parser.add_argument("--cli-archive", type=Path, required=True)
    parser.add_argument(
        "--results-dir", type=Path, required=True, help="new evidence directory"
    )
    args = parser.parse_args()
    results = args.results_dir.resolve()
    results.mkdir(parents=True, exist_ok=False)
    evidence = {
        "status": "failed",
        "stage": "candidate",
        "coverage": "native-core-image-smoke",
    }
    token = "noctiforge-core-smoke-" + uuid.uuid4().hex
    containers, images = [], []
    network_created = False
    state = None
    log = (results / "commands.log").open("w")

    def interrupted(signum, _frame):
        raise RuntimeError(f"qualification interrupted by signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)

    def run(*command, check=True, timeout=60, env=None):
        log.write("$ " + " ".join(map(str, command)) + "\n")
        log.flush()
        try:
            output = subprocess.run(
                list(map(str, command)),
                check=False,
                capture_output=True,
                timeout=timeout,
                env=env,
            )
        except subprocess.TimeoutExpired as error:
            log.write((error.stdout or b"").decode(errors="replace"))
            log.write((error.stderr or b"").decode(errors="replace"))
            log.write(f"command timed out after {timeout} seconds\n")
            log.flush()
            raise
        log.write(
            output.stdout.decode(errors="replace")
            + output.stderr.decode(errors="replace")
        )
        log.flush()
        if check and output.returncode:
            raise RuntimeError(
                f"command failed ({output.returncode}): {' '.join(map(str, command))}"
            )
        return output

    def docker(*command, **kwargs):
        return run("docker", *command, **kwargs)

    def health(name, port, path, check=True):
        return docker(
            "exec",
            name,
            "/bin/curl",
            "--fail",
            "--silent",
            "--show-error",
            "--max-time",
            "2",
            f"http://127.0.0.1:{port}/{path}",
            check=check,
            timeout=5,
        )

    def ready(name, port):
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if (
                docker("inspect", "--format", "{{.State.Running}}", name).stdout.strip()
                != b"true"
            ):
                raise RuntimeError(f"{name} exited before readiness")
            if health(name, port, "readyz", check=False).returncode == 0:
                health(name, port, "healthz")
                return
            time.sleep(1)
        raise RuntimeError(f"{name} readiness/registration timed out")

    def endpoint(name, port):
        # On native Linux the local daemon's internal bridge is host-reachable.
        # Internal networks intentionally do not provide published-port mappings.
        inspected = json.loads(docker("inspect", name).stdout)[0]
        address = inspected["NetworkSettings"]["Networks"][token]["IPAddress"]
        if not address:
            raise RuntimeError(f"{name} has no private bridge address")
        return f"{address}:{port}"

    def start(service, *flags, storage=False):
        name = token + "-" + service
        containers.append(name)
        options = [
            "--detach",
            "--name",
            name,
            "--network",
            token,
            "--network-alias",
            service,
            "--read-only",
            "--user",
            "65532:65532",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
        ]
        if storage:
            # A fresh per-container filesystem: no publisher/server cache can be inherited.
            options += [
                "--tmpfs",
                "/data:rw,noexec,nosuid,uid=65532,gid=65532,mode=0700,size=128m",
            ]
        docker("run", *options, image_refs[service], *flags)
        return name

    def invoke(phase):
        invocation_id = str(uuid.uuid4())
        response = run(
            "grpcurl",
            "-plaintext",
            "-max-time",
            "40",
            "-import-path",
            "@PROTO@",
            "-proto",
            "scheduler/v0/scheduler.proto",
            "-d",
            json.dumps(
                {
                    "digest": digest,
                    "invocation": {
                        "payload": "e30=",
                        "context": {"invocationId": invocation_id},
                    },
                }
            ),
            scheduler_endpoint,
            "noctiforge.scheduler.v0.SchedulerService/Invoke",
            timeout=45,
        )
        decoded = json.loads(response.stdout)
        if (
            set(decoded) != {"output"}
            or base64.b64decode(decoded["output"], validate=True) != b"ok"
        ):
            raise RuntimeError(
                f"{phase}: expected exactly output bytes 'ok', got {decoded!r}"
            )
        (results / f"{phase}-response.json").write_bytes(response.stdout)
        evidence[phase] = {
            "invocationId": invocation_id,
            "outputBase64": decoded["output"],
        }

    try:
        if platform.system() != "Linux":
            raise RuntimeError("native Linux is required")
        architecture = {"x86_64": "amd64", "aarch64": "arm64"}[platform.machine()]
        candidates, image_refs = {}, {}
        for service in ("artifact", "scheduler", "worker"):
            candidate = getattr(args, service + "_image").resolve()
            metadata = json.loads((candidate / "candidate.json").read_text())
            archive = candidate / "image.tar"
            with archive.open("rb") as source:
                checksum = hashlib.file_digest(source, "sha256").hexdigest()
            if metadata["archiveSha256"] != checksum:
                raise RuntimeError(f"{service} archive checksum mismatch")
            if (
                metadata["service"],
                metadata["os"],
                metadata["architecture"],
                metadata["system"],
            ) != (service, "linux", architecture, platform.machine() + "-linux"):
                raise RuntimeError(
                    f"{service} candidate must match native Linux architecture"
                )
            candidates[service] = metadata
        evidence["candidates"] = candidates
        versions = {metadata["version"] for metadata in candidates.values()}
        if len(versions) != 1:
            raise RuntimeError("service candidate versions differ")
        version = versions.pop()
        cli_candidate = args.cli_archive.resolve()
        cli_metadata = json.loads((cli_candidate / "metadata.json").read_text())
        archive_name = f"noctiforge-cli-{version}-linux-{platform.machine()}.tar.gz"
        cli_archive = cli_candidate / archive_name
        with cli_archive.open("rb") as source:
            cli_checksum = hashlib.file_digest(source, "sha256").hexdigest()
        if cli_metadata != {
            "schema_version": 1,
            "component": "cli",
            "version": version,
            "os": "linux",
            "architecture": platform.machine(),
            "archive": archive_name,
            "sha256": cli_checksum,
        }:
            raise RuntimeError("CLI archive identity/version/platform mismatch")
        evidence["cliCandidate"] = cli_metadata
        evidence["stage"] = "environment"
        daemon = (
            docker("info", "--format", "{{.OSType}}/{{.Architecture}}")
            .stdout.decode()
            .strip()
        )
        if daemon not in ("linux/" + platform.machine(), "linux/" + architecture):
            raise RuntimeError("Docker daemon is not on the native Linux architecture")
        evidence["stage"] = "packaging"
        for service, metadata in candidates.items():
            archive = getattr(args, service + "_image").resolve() / "image.tar"
            raw = run(
                "skopeo", "inspect", "--raw", "oci-archive:" + str(archive)
            ).stdout
            if (
                "sha256:" + hashlib.sha256(raw).hexdigest()
                != metadata["manifestDigest"]
            ):
                raise RuntimeError(f"{service} OCI manifest mismatch")
            image = "localhost/" + token + "-" + service + ":candidate"
            # Register ownership before import so interrupted imports are cleaned up too.
            images.append(image)
            run(
                "skopeo",
                "copy",
                "--insecure-policy",
                "oci-archive:" + str(archive),
                "docker-daemon:" + image,
                timeout=300,
            )
            inspected = json.loads(docker("image", "inspect", image).stdout)[0]
            if (
                inspected["Id"],
                inspected["Architecture"],
                inspected["Os"],
                inspected["Config"]["Labels"]["org.opencontainers.image.version"],
            ) != (metadata["configDigest"], architecture, "linux", version):
                raise RuntimeError(f"{service} loaded config/version/platform mismatch")
            image_refs[service] = image
        state = Path(tempfile.mkdtemp(prefix=token + "-"))
        with tarfile.open(cli_archive, "r:gz") as archive:
            archive.extractall(state / "cli", filter="data")
        cli = state / "cli" / archive_name.removesuffix(".tar.gz") / "noctiforge"
        env = dict(os.environ, RUST_LOG="info")
        env.pop("NOCTIFORGE_ARTIFACT_ENDPOINT", None)
        if run(cli, "--version", env=env).stdout.strip() != f"cli {version}".encode():
            raise RuntimeError("extracted CLI version differs from candidate")
        publisher = state / "publisher"
        publisher.mkdir()
        evidence["storage"] = {
            "publisher": "disposable host directory, never mounted into services",
            "artifact": "fresh artifact-container /data tmpfs",
            "worker": "fresh independent worker-container /data tmpfs, initially empty",
        }
        evidence["stage"] = "application"
        network_created = True
        docker("network", "create", "--internal", token)
        artifact = start(
            "artifact",
            "--listen",
            "0.0.0.0:50051",
            "--storage-path",
            "/data",
            "--health-listen",
            "127.0.0.1:51051",
            storage=True,
        )
        scheduler = start(
            "scheduler",
            "--listen",
            "0.0.0.0:50053",
            "--health-listen",
            "127.0.0.1:51053",
        )
        ready(artifact, 51051)
        # Scheduler liveness is independent of registration; readiness must be false.
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if health(scheduler, 51053, "healthz", check=False).returncode == 0:
                break
            time.sleep(1)
        else:
            raise RuntimeError("scheduler did not become live")
        unready = health(scheduler, 51053, "readyz", check=False)
        if unready.returncode != 22 or b"503" not in unready.stderr:
            raise RuntimeError(
                "scheduler must return HTTP 503 before Worker registration"
            )
        artifact_endpoint = "http://" + endpoint(artifact, 50051)
        scheduler_endpoint = endpoint(scheduler, 50053)
        digest = (
            run(cli, "--storage-path", publisher, "import", "@FIXTURE@", env=env)
            .stdout.decode()
            .strip()
        )
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise RuntimeError("CLI import did not return a Manifest digest")
        pushed = run(
            cli,
            "--storage-path",
            publisher,
            "push",
            digest,
            "--remote",
            artifact_endpoint,
            env=env,
        )
        if pushed.stdout.decode().strip() != digest:
            raise RuntimeError(
                "CLI publication did not confirm imported Manifest digest"
            )
        # No CLI state or artifact-server storage is mounted into this container.
        worker = start(
            "worker",
            "--listen",
            "0.0.0.0:50052",
            "--storage-path",
            "/data",
            "--health-listen",
            "127.0.0.1:51052",
            "--remote",
            "http://artifact:50051",
            "--scheduler-endpoint",
            "http://scheduler:50053",
            "--worker-id",
            token,
            "--advertise-endpoint",
            "http://worker:50052",
            "--max-concurrency",
            "1",
            "--max-idle-instances",
            "0",
            storage=True,
        )
        ready(worker, 51052)
        ready(scheduler, 51053)
        evidence["registration"] = (
            "scheduler readiness changed from 503 to 200 after sole Worker startup"
        )
        evidence["advertisedEndpoint"] = (
            "http://worker:50052 (private network DNS, not a wildcard or loopback)"
        )
        evidence["manifestDigest"] = digest
        invoke("coldRemoteInvocation")
        # No retained guest instances; a new invocation must resolve from the independent cache.
        docker("stop", "--time", "35", artifact, timeout=45)
        invoke("offlineCachedInvocation")
        evidence.update(status="passed", stage="complete")
    except Exception as error:
        evidence["error"] = str(error)
        raise
    finally:
        cleanup_errors = []
        for name in reversed(containers):
            try:
                output = docker("logs", name, check=False)
                (results / (name + ".log")).write_bytes(output.stdout + output.stderr)
                inspected = docker("inspect", name, check=False)
                (results / (name + ".inspect.json")).write_bytes(inspected.stdout)
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                cleanup_errors.append(str(error))
            try:
                docker("rm", "--force", name)
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                cleanup_errors.append(str(error))
        if network_created:
            try:
                docker("network", "rm", token)
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                cleanup_errors.append(str(error))
        for image in images:
            try:
                # An interrupted import may not have installed its alias.
                if docker("image", "inspect", image, check=False).returncode == 0:
                    docker("image", "rm", image)
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                cleanup_errors.append(str(error))
        if state is not None:
            try:
                shutil.rmtree(state)
            except OSError as error:
                cleanup_errors.append(str(error))
        if cleanup_errors:
            evidence.update(
                status="failed", stage="cleanup", cleanupErrors=cleanup_errors
            )
        (results / "result.json").write_text(json.dumps(evidence, indent=2) + "\n")
        log.close()
        if cleanup_errors:
            raise RuntimeError("owned container/state cleanup failed; see result.json")


if __name__ == "__main__":
    main()
