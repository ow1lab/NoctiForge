"""Native acceptance check for the exact artifact-server OCI candidate."""

import argparse
import base64
import hashlib
import json
import platform
import signal
import subprocess
import time
import uuid
from pathlib import Path

# Minimal valid WASM module; no execution is needed for Artifact publication.
BLOB = b"\x00asm\x01\x00\x00\x00"
BLOB_DIGEST = "93a44bbb96c751218e4c00d479e4c14358122a389acca16205b1e4d0dc5f9476"
MANIFEST = (
    "schema_version: 1\nmain:\n"
    f"  digest: {BLOB_DIGEST}\n  size: 8\n  media_type: application/wasm\n"
    "runtime: wasm\n"
).encode()
MANIFEST_DIGEST = "c49e611380d146d2d44241b1b433ac45c1b4a73a41483e7370adfc303d84050d"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image", type=Path, required=True, help="OCI candidate directory"
    )
    parser.add_argument(
        "--results-dir", type=Path, required=True, help="new evidence directory"
    )
    args = parser.parse_args()
    results = args.results_dir.resolve()
    results.mkdir(parents=True, exist_ok=False)
    evidence = {
        "status": "failed",
        "stage": "candidate",
        "coverage": "native-artifact-image-smoke",
    }
    token = "noctiforge-artifact-smoke-" + uuid.uuid4().hex
    image = "localhost/" + token + ":candidate"
    containers = []
    network_created = False
    loaded = False
    log = (results / "commands.log").open("w")

    def run(*command, check=True, timeout=60):
        log.write("$ " + " ".join(map(str, command)) + "\n")
        log.flush()
        output = subprocess.run(
            list(map(str, command)), check=False, capture_output=True, timeout=timeout
        )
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

    def rpc(method, request, check=True):
        return run(
            "grpcurl",
            "-plaintext",
            "-max-time",
            "10",
            "-import-path",
            "@PROTO@",
            "-proto",
            "artifact/v0/artifact.proto",
            "-d",
            json.dumps(request),
            endpoint,
            "noctiforge.artifact.v0.ArtifactService/" + method,
            check=check,
        )

    def read(method, digest):
        return base64.b64decode(
            json.loads(rpc(method, {"digest": digest}).stdout)["content"], validate=True
        )

    def interrupted(signum, _frame):
        # Block both signals atomically before unwinding so a second cancellation
        # cannot replace the diagnosed failure or interrupt entry into cleanup.
        signal.pthread_sigmask(signal.SIG_BLOCK, previous_handlers)
        raise RuntimeError(f"Artifact image smoke interrupted by signal {signum}")

    previous_handlers = {
        signum: signal.getsignal(signum) for signum in (signal.SIGTERM, signal.SIGINT)
    }
    previous_mask = signal.pthread_sigmask(signal.SIG_BLOCK, [])
    try:
        for signum in previous_handlers:
            signal.signal(signum, interrupted)
        candidate = args.image.resolve()
        metadata = json.loads((candidate / "candidate.json").read_text())
        evidence["candidate"] = metadata
        archive = candidate / "image.tar"
        with archive.open("rb") as source:
            evidence["archiveSha256"] = hashlib.file_digest(
                source, "sha256"
            ).hexdigest()
        if evidence["archiveSha256"] != metadata["archiveSha256"]:
            raise RuntimeError("OCI archive checksum does not match candidate metadata")
        if metadata["service"] != "artifact" or metadata["os"] != "linux":
            raise RuntimeError("expected a Linux artifact-server candidate")
        evidence["stage"] = "environment"
        expected_arch = {"x86_64": "amd64", "aarch64": "arm64"}[platform.machine()]
        if metadata["architecture"] != expected_arch:
            raise RuntimeError("candidate architecture does not match native host")
        evidence["stage"] = "packaging"
        raw = run("skopeo", "inspect", "--raw", "oci-archive:" + str(archive)).stdout
        manifest_digest = "sha256:" + hashlib.sha256(raw).hexdigest()
        if manifest_digest != metadata["manifestDigest"]:
            raise RuntimeError("OCI manifest digest does not match candidate metadata")
        evidence["stage"] = "environment"
        docker("info")
        evidence["stage"] = "packaging"
        run(
            "skopeo",
            "copy",
            "--insecure-policy",
            "oci-archive:" + str(archive),
            "docker-daemon:" + image,
            timeout=300,
        )
        loaded = True
        inspected = json.loads(docker("image", "inspect", image).stdout)[0]
        if (
            inspected["Id"] != metadata["configDigest"]
            or inspected["Architecture"] != expected_arch
            or inspected["Os"] != "linux"
        ):
            raise RuntimeError(
                "loaded image config/platform differs from qualified OCI candidate"
            )
        evidence["loadedConfigDigest"] = inspected["Id"]
        if (
            inspected["Config"]["Labels"]["org.opencontainers.image.version"]
            != metadata["version"]
        ):
            raise RuntimeError("loaded image version differs from candidate metadata")
        evidence["stage"] = "application"
        # Internal bridges can suppress host port publication (Docker 28).
        # Use an owned bridge and publish RPC only on the trusted host's loopback.
        docker("network", "create", "--driver", "bridge", token)
        network_created = True
        storage = results / "storage"
        storage.mkdir()
        storage.chmod(0o777)
        if str(storage).startswith("/nix/store/"):
            raise RuntimeError("smoke storage must be outside the Nix store")
        evidence["storagePath"] = str(storage)
        name = token + "-server"
        containers.append(name)
        docker(
            "run",
            "--detach",
            "--name",
            name,
            "--network",
            token,
            "--read-only",
            "--user",
            "65532:65532",
            "--cap-drop=ALL",
            "--publish",
            "127.0.0.1::50051",
            "--mount",
            f"type=bind,src={storage},dst=/data",
            image,
            "--listen",
            "0.0.0.0:50051",
            "--storage-path",
            "/data",
            "--health-listen",
            "127.0.0.1:51051",
        )
        port = docker("port", name, "50051/tcp").stdout.decode().strip()
        endpoint = port
        for _ in range(60):
            if (
                docker("inspect", "--format", "{{.State.Running}}", name).stdout.strip()
                != b"true"
            ):
                raise RuntimeError("artifact image exited before readiness")
            if (
                docker(
                    "exec",
                    name,
                    "/bin/curl",
                    "--fail",
                    "--silent",
                    "--max-time",
                    "2",
                    "http://127.0.0.1:51051/readyz",
                    check=False,
                ).returncode
                == 0
            ):
                break
            time.sleep(1)
        else:
            raise RuntimeError("artifact image did not become ready")
        docker(
            "exec",
            name,
            "/bin/curl",
            "--fail",
            "--silent",
            "--max-time",
            "2",
            "http://127.0.0.1:51051/healthz",
        )
        # Probe the configured public service, not reflection or a log message.
        publication = {
            "expected_digest": MANIFEST_DIGEST,
            "manifest": base64.b64encode(MANIFEST).decode(),
            "blob": base64.b64encode(BLOB).decode(),
        }
        for _ in range(2):
            assert (
                json.loads(rpc("Publish", publication).stdout)["digest"]
                == MANIFEST_DIGEST
            ), "publication did not confirm the expected Manifest digest"
        manifest = read("GetManifest", MANIFEST_DIGEST)
        blob = read("GetBlob", BLOB_DIGEST)
        assert (
            manifest == MANIFEST
            and hashlib.sha256(manifest).hexdigest() == MANIFEST_DIGEST
        ), "retrieved Manifest bytes/digest differ from the expected Artifact"
        assert blob == BLOB and hashlib.sha256(blob).hexdigest() == BLOB_DIGEST, (
            "retrieved blob bytes/digest differ from the expected Artifact"
        )
        # An unsupported schema cannot publish its otherwise new blob.
        rejected_blob = b"unsupported-schema"
        rejected_digest = hashlib.sha256(rejected_blob).hexdigest()
        rejected_manifest = (
            MANIFEST.replace(b"schema_version: 1", b"schema_version: 2")
            .replace(BLOB_DIGEST.encode(), rejected_digest.encode())
            .replace(b"size: 8", b"size: 18")
        )
        rejected = rpc(
            "Publish",
            {
                "expected_digest": hashlib.sha256(rejected_manifest).hexdigest(),
                "manifest": base64.b64encode(rejected_manifest).decode(),
                "blob": base64.b64encode(rejected_blob).decode(),
            },
            check=False,
        )
        assert rejected.returncode != 0 and b"InvalidArgument" in rejected.stderr, (
            "unsupported Manifest schema was not rejected with InvalidArgument"
        )
        missing = rpc("GetBlob", {"digest": rejected_digest}, check=False)
        assert missing.returncode != 0 and b"NotFound" in missing.stderr, (
            "rejected publication left its blob readable"
        )
        missing_manifest = rpc(
            "GetManifest",
            {"digest": hashlib.sha256(rejected_manifest).hexdigest()},
            check=False,
        )
        assert (
            missing_manifest.returncode != 0 and b"NotFound" in missing_manifest.stderr
        ), "rejected publication left its Manifest readable"
        assert read("GetManifest", MANIFEST_DIGEST) == MANIFEST, (
            "rejected publication changed an existing Artifact"
        )
        # Restart the sole owner before verifying durable retrieval.
        docker("restart", name)
        for _ in range(60):
            if (
                docker(
                    "exec",
                    name,
                    "/bin/curl",
                    "--fail",
                    "--silent",
                    "--max-time",
                    "2",
                    "http://127.0.0.1:51051/readyz",
                    check=False,
                ).returncode
                == 0
            ):
                break
            time.sleep(1)
        else:
            raise RuntimeError("restarted artifact image did not become ready")
        endpoint = docker("port", name, "50051/tcp").stdout.decode().strip()
        assert read("GetBlob", BLOB_DIGEST) == BLOB, (
            "blob was not durable after restart"
        )
        assert read("GetManifest", MANIFEST_DIGEST) == MANIFEST, (
            "Manifest was not durable after restart"
        )
        docker("stop", "--time", "35", name)
        # A distinct process/directory must fail closed on unwritable storage.
        blocked = results / "unwritable-storage"
        blocked.mkdir(mode=0o555)
        bad = token + "-unwritable"
        containers.append(bad)
        docker(
            "run",
            "--detach",
            "--name",
            bad,
            "--network",
            token,
            "--read-only",
            "--user",
            "65532:65532",
            "--cap-drop=ALL",
            "--mount",
            f"type=bind,src={blocked},dst=/data,readonly",
            image,
            "--storage-path",
            "/data",
        )
        exit_code = docker("wait", bad, timeout=30).stdout.strip()
        assert exit_code.isdigit() and int(exit_code) != 0, (
            "unwritable storage was accepted"
        )
        evidence.update(
            status="passed",
            stage="complete",
            manifestDigest=MANIFEST_DIGEST,
            blobDigest=BLOB_DIGEST,
            unwritableStorage="rejected",
        )
    except Exception as error:
        evidence["error"] = str(error)
        raise
    finally:
        # Parent timeout termination targets the whole process group. Ignore further
        # cancellation here (and in cleanup children) until evidence is persisted.
        signal.pthread_sigmask(signal.SIG_BLOCK, previous_handlers)
        for signum in previous_handlers:
            signal.signal(signum, signal.SIG_IGN)
        try:
            cleanup_commands = []
            for name in containers:
                try:
                    output = docker("logs", name, check=False)
                    (results / (name + ".log")).write_bytes(
                        output.stdout + output.stderr
                    )
                except (
                    OSError,
                    RuntimeError,
                    subprocess.SubprocessError,
                ) as cleanup_error:
                    evidence.setdefault("cleanupErrors", []).append(str(cleanup_error))
                cleanup_commands.append(("rm", "--force", name))
            if network_created:
                cleanup_commands.append(("network", "rm", token))
            if loaded:
                cleanup_commands.append(("image", "rm", image))
            for command in cleanup_commands:
                try:
                    docker(*command)
                except (
                    OSError,
                    RuntimeError,
                    subprocess.SubprocessError,
                ) as cleanup_error:
                    evidence.setdefault("cleanupErrors", []).append(str(cleanup_error))
            if evidence.get("cleanupErrors"):
                evidence.update(status="failed", stage="cleanup")
            (results / "result.json").write_text(json.dumps(evidence, indent=2) + "\n")
            log.close()
            if evidence.get("cleanupErrors"):
                raise RuntimeError(
                    "owned container resource cleanup failed; see result.json"
                )
        finally:
            for signum, handler in previous_handlers.items():
                signal.signal(signum, handler)
            signal.pthread_sigmask(signal.SIG_SETMASK, previous_mask)


if __name__ == "__main__":
    # Assertions are qualification gates, even when called from an optimized environment.
    if not __debug__:
        raise RuntimeError("qualification must run with Python assertions enabled")
    main()
