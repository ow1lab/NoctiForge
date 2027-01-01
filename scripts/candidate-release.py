#!/usr/bin/env python3
"""Prepare and qualify retained Core candidates. Never publishes a release."""

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


SYSTEMS = {"x86_64-linux": "amd64", "aarch64-linux": "arm64"}
E2E_REPOSITORY = "https://github.com/ow1lab/noctiforge-e2e"
E2E_REVISION = "ca8749ffed386b1ebd9fb1bcb5624a750403c503"
E2E_FLAKE = "github:ow1lab/noctiforge-e2e/" + E2E_REVISION
SERVICES = ("artifact", "scheduler", "worker")
NATIVE_CHECKS = {
    "preflight",
    "flake",
    "checks",
    "bundle",
    "cli-smoke",
    "artifact-smoke",
    "core-smoke",
}


def artifact_smoke_matches(report, identities):
    return (
        report.get("status") == "passed"
        and report.get("coverage") == "native-artifact-image-smoke"
        and report.get("candidate") == identities["artifact"]
    )


def core_smoke_matches(report, identities):
    return (
        report.get("status") == "passed"
        and report.get("coverage") == "native-core-image-smoke"
        and report.get("candidates") == {key: identities[key] for key in SERVICES}
        and report.get("cliCandidate") == identities["cli"]
    )


def e2e_outcome_complete(report):
    return (
        report.get("status") == "passed"
        and report.get("failure_class") is None
        and report.get("cleanup") == {"complete": True, "errors": []}
        and report.get("sources_unchanged") is True
    )


def e2e_candidates_match(report, descriptor, identities):
    return (
        report.get("core_candidate") == descriptor
        and report.get("verified_candidates") == identities
        and report.get("coverage") == "x86_64-linux-sdk-http"
    )


def e2e_harness_matches(report, result_reference):
    harness = report.get("harness") or {}
    identity = json.loads(harness.get("identity") or "{}")
    return (
        harness.get("repository") == E2E_REPOSITORY
        and identity.get("revision") == E2E_REVISION
        and bool(identity.get("source_nar_hash"))
        and bool(re.fullmatch(r"[0-9a-f]{64}", harness.get("runner_sha256", "")))
        and report.get("result_reference") == result_reference
    )


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


class Failure(RuntimeError):
    def __init__(self, message, category="application"):
        super().__init__(message)
        self.category = category


class Preparation:
    def __init__(self, args, result):
        self.args, self.result = args, result
        self.out = args.out.resolve()

    def run(self, stage, command, timeout=3600):
        self.result["stage"] = stage
        log = self.out / (stage + ".log")
        diagnostic = self.out / (stage + ".stderr.log")
        with log.open("wb") as stream, diagnostic.open("wb") as stderr:
            stream.write((json.dumps(command) + "\n").encode())
            stream.flush()
            try:
                process = subprocess.Popen(
                    command,
                    cwd=ROOT,
                    stdout=stream,
                    stderr=stderr,
                    start_new_session=True,
                )
                try:
                    code = process.wait(timeout=timeout)
                except BaseException:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=300)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait()
                    raise
            except FileNotFoundError as error:
                raise Failure(str(error), "environment/dependency") from error
        text = log.read_text(errors="replace")
        diagnostics = diagnostic.read_text(errors="replace")
        if code:
            category = "application"
            if re.search(
                r"unable to download|Could not resolve|Connection refused|permission denied.*docker|cannot connect to.*docker|No space left on device|network is unreachable|TLS.*failed",
                text + diagnostics,
                re.IGNORECASE,
            ):
                category = "environment/dependency"
            smoke_result = self.out / stage / "result.json"
            if stage in ("artifact-smoke", "core-smoke") and smoke_result.exists():
                report = json.loads(smoke_result.read_text())
                if report.get("stage") == "environment":
                    category = "environment/dependency"
            raise Failure(
                f"{stage} failed (exit {code}); see {log.name} and {diagnostic.name}",
                category,
            )
        return text.split("\n", 1)[1]

    def preflight(self, version):
        self.run("clean-source", ["git", "diff-index", "--quiet", "HEAD", "--"], 30)
        self.run(
            "preflight",
            [
                "nix",
                "run",
                "--no-update-lock-file",
                ".#release-preflight",
                "--",
                self.args.tag,
            ],
        )
        self.result.update(
            version=version,
            tag=self.args.tag,
            core_sha=self.run("source", ["git", "rev-parse", "HEAD"], 30).strip(),
            build_inputs={
                name: sha256(ROOT / name)
                for name in (
                    "flake.lock",
                    "Cargo.lock",
                    "rust-toolchain.toml",
                    "Cargo.toml",
                )
            },
        )

    def native(self, version):
        system = self.args.system
        if system not in SYSTEMS:
            raise Failure("A supported native --system is required")
        self.result.update(system=system, checks={"preflight": "passed"})
        current = self.run(
            "native-host",
            ["nix", "eval", "--impure", "--raw", "--expr", "builtins.currentSystem"],
            60,
        ).strip()
        if current != system:
            raise Failure(
                "Native runner architecture mismatch", "environment/dependency"
            )
        self.run(
            "flake",
            [
                "nix",
                "flake",
                "check",
                "--no-update-lock-file",
                "--all-systems",
                "--no-build",
            ],
        )
        self.result["checks"]["flake"] = "passed"
        names = json.loads(
            self.run(
                "check-names",
                [
                    "nix",
                    "eval",
                    "--no-update-lock-file",
                    "--json",
                    f".#checks.{system}",
                    "--apply",
                    "builtins.attrNames",
                ],
            )
        )
        if not names or not {
            "tests",
            "smoke",
            "cli-archive",
            "release-version",
            "release-preflight",
        }.issubset(names):
            raise Failure("Missing required workspace/application checks")
        self.run(
            "checks",
            [
                "nix",
                "build",
                "--no-update-lock-file",
                "--no-link",
                "--print-build-logs",
                *[f".#checks.{system}.{name}" for name in names],
            ],
        )
        self.result["checks"]["checks"] = "passed"
        self.run(
            "bundle",
            [
                "nix",
                "build",
                "--no-update-lock-file",
                "--no-link",
                "--print-build-logs",
                f".#packages.{system}.all",
            ],
        )
        self.result["checks"]["bundle"] = "passed"
        candidates = self.out / "candidates"
        candidates.mkdir()
        for service in ("cli", "artifact", "scheduler", "worker"):
            package = (
                "noctiforge-cli-archive"
                if service == "cli"
                else f"noctiforge-{service}-image"
            )
            built = json.loads(
                self.run(
                    "build-" + service,
                    [
                        "nix",
                        "build",
                        "--no-update-lock-file",
                        "--no-link",
                        "--json",
                        f".#packages.{system}.{package}",
                    ],
                )
            )
            shutil.copytree(built[0]["outputs"]["out"], candidates / service)
        self.run(
            "cli-smoke",
            [
                "bash",
                str(ROOT / "scripts/smoke-cli-archive.sh"),
                str(candidates / "cli"),
                version,
                system.removesuffix("-linux"),
            ],
            300,
        )
        self.result["checks"]["cli-smoke"] = "passed"
        self.run(
            "artifact-smoke",
            [
                "nix",
                "run",
                "--no-update-lock-file",
                ".#artifact-image-smoke",
                "--",
                "--image",
                str(candidates / "artifact"),
                "--results-dir",
                str(self.out / "artifact-smoke"),
            ],
            900,
        )
        artifact = json.loads((self.out / "artifact-smoke/result.json").read_text())
        if artifact.get("status") != "passed":
            raise Failure("Missing passed artifact smoke result")
        self.result["checks"]["artifact-smoke"] = "passed"
        self.run(
            "core-smoke",
            [
                "nix",
                "run",
                "--no-update-lock-file",
                ".#core-image-smoke",
                "--",
                *[
                    arg
                    for service in ("artifact", "scheduler", "worker")
                    for arg in ("--" + service + "-image", str(candidates / service))
                ],
                "--cli-archive",
                str(candidates / "cli"),
                "--results-dir",
                str(self.out / "core-smoke"),
            ],
            1200,
        )
        core = json.loads((self.out / "core-smoke/result.json").read_text())
        if core.get("status") != "passed":
            raise Failure("Missing passed Core smoke result")
        self.result["checks"]["core-smoke"] = "passed"
        self.result["candidates"] = {
            service: json.loads(
                (
                    candidates
                    / service
                    / ("metadata.json" if service == "cli" else "candidate.json")
                ).read_text()
            )
            for service in ("cli", "artifact", "scheduler", "worker")
        }

    def qualify(self, version):
        if self.args.native_root is None:
            raise Failure("--native-root is required")
        native = self.out / "native"
        native.mkdir()
        identities = {}
        for system in SYSTEMS:
            self.result["stage"] = "verify-" + system
            source = self.args.native_root / system
            if not (source / "result.json").is_file():
                raise Failure("Missing native architecture result: " + system)
            shutil.copytree(source, native / system)
            report = json.loads((native / system / "result.json").read_text())
            if (
                any(
                    report.get(key) != self.result[key]
                    for key in ("core_sha", "version", "tag", "build_inputs")
                )
                or report.get("system") != system
            ):
                raise Failure("Native source/build inputs mismatch: " + system)
            if report.get("status") != "passed" or report.get(
                "checks"
            ) != dict.fromkeys(NATIVE_CHECKS, "passed"):
                raise Failure(
                    "Missing or failed required native checks: " + system,
                    report.get("failure_class") or "application",
                )
            candidates = native / system / "candidates"
            identities[system] = verify_candidates(candidates, system, version)
            if report.get("candidates") != identities[system]:
                raise Failure("Native tested candidate identities mismatch: " + system)
            artifact = json.loads(
                (native / system / "artifact-smoke/result.json").read_text()
            )
            core = json.loads((native / system / "core-smoke/result.json").read_text())
            if not artifact_smoke_matches(artifact, identities[system]):
                raise Failure(
                    "Artifact native result is not bound to candidate: " + system
                )
            if not core_smoke_matches(core, identities[system]):
                raise Failure("Core native result is not bound to candidate: " + system)
        self.result["stage"] = "assemble-indices"
        self.result["images"] = {}
        self.result["cli"] = {}
        for system in SYSTEMS:
            metadata = identities[system]["cli"]
            self.result["cli"][system] = {
                "archive": str(
                    Path("native") / system / "candidates/cli" / metadata["archive"]
                ),
                "sha256": metadata["sha256"],
            }
        for service in SERVICES:
            layout = self.out / "multiarch" / service
            blobs = layout / "blobs/sha256"
            blobs.mkdir(parents=True)
            entries = []
            for system, arch in SYSTEMS.items():
                candidate = native / system / "candidates" / service
                metadata = identities[system][service]
                manifest = (candidate / "manifest.json").read_bytes()
                parsed = json.loads(manifest)
                with tarfile.open(candidate / "image.tar") as archive:
                    for entry in [
                        {"digest": metadata["manifestDigest"], "size": len(manifest)},
                        parsed["config"],
                        *parsed["layers"],
                    ]:
                        copy_blob(archive, entry, blobs)
                entries.append(
                    {
                        "mediaType": parsed["mediaType"],
                        "digest": metadata["manifestDigest"],
                        "size": len(manifest),
                        "platform": {"os": "linux", "architecture": arch},
                    }
                )
            index = {
                "schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.index.v1+json",
                "manifests": entries,
            }
            index_file = layout / "candidate-index.json"
            write_json(index_file, index)
            digest = "sha256:" + sha256(index_file)
            shutil.copyfile(index_file, blobs / digest[7:])
            write_json(
                layout / "index.json",
                {
                    "schemaVersion": 2,
                    "manifests": [
                        {
                            "mediaType": index["mediaType"],
                            "digest": digest,
                            "size": index_file.stat().st_size,
                            "annotations": {
                                "org.opencontainers.image.ref.name": "candidate"
                            },
                        }
                    ],
                },
            )
            write_json(layout / "oci-layout", {"imageLayoutVersion": "1.0.0"})
            self.result["images"][service] = {
                "digest": digest,
                "layout": str(layout.relative_to(self.out)),
                "index_file": str(index_file.relative_to(self.out)),
                "manifests": entries,
            }
        x86 = identities["x86_64-linux"]
        candidates = native / "x86_64-linux/candidates"
        descriptor = {
            "schema_version": 1,
            "core_sha": self.result["core_sha"],
            "version": version,
            "cli": {
                "directory": str(candidates / "cli"),
                "sha256": x86["cli"]["sha256"],
            },
            "images": {
                service: {
                    "directory": str(candidates / service),
                    "archive_sha256": x86[service]["archiveSha256"],
                    "manifest_digest": x86[service]["manifestDigest"],
                }
                for service in SERVICES
            },
        }
        descriptor_path = self.out / "e2e-candidate.json"
        write_json(descriptor_path, descriptor)
        self.result["e2e_requested"] = {
            "repository": E2E_REPOSITORY,
            "revision": E2E_REVISION,
        }
        error = None
        try:
            self.run(
                "e2e",
                [
                    "nix",
                    "run",
                    "--no-update-lock-file",
                    E2E_FLAKE,
                    "--",
                    "--core-candidate",
                    str(descriptor_path),
                    "--results-dir",
                    str(self.out / "e2e"),
                ],
                7500,
            )
        except Failure as failure:
            error = failure
        result_path = self.out / "e2e/result.json"
        if not result_path.exists():
            raise error or Failure("Missing E2E result")
        e2e = json.loads(result_path.read_text())
        self.result["e2e"] = {
            key: e2e.get(key)
            for key in (
                "status",
                "failure_class",
                "coverage",
                "harness",
                "result_reference",
            )
        }
        self.result["e2e"]["retained_result"] = "e2e/result.json"
        if error or e2e.get("status") != "passed":
            raise Failure(
                "E2E qualification failed; see e2e/result.json",
                e2e.get("failure_class")
                or (error.category if error else "application"),
            )
        if not e2e_outcome_complete(e2e):
            raise Failure("Inconsistent or incomplete passed E2E outcome")
        if not e2e_candidates_match(e2e, descriptor, x86):
            raise Failure("E2E result is not bound to the exact candidate")
        if not e2e_harness_matches(e2e, str(result_path)):
            raise Failure("Missing or wrong pinned E2E harness/result identity")
        self.result.update(
            ready_for_promotion=True,
            coverage={"native": list(SYSTEMS), "e2e": "x86_64-linux-sdk-http"},
        )


def copy_blob(archive, descriptor, destination=None):
    digest = descriptor["digest"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Failure("Invalid OCI blob digest")
    source = archive.extractfile("blobs/sha256/" + digest[7:])
    if source is None:
        raise Failure("Missing OCI blob")
    with source:
        actual = hashlib.file_digest(source, "sha256").hexdigest()
    if actual != digest[7:]:
        raise Failure("OCI blob checksum mismatch")
    member = archive.getmember("blobs/sha256/" + digest[7:])
    if member.size != descriptor["size"]:
        raise Failure("OCI blob size mismatch")
    if destination is not None:
        with (
            archive.extractfile(member) as source,
            (destination / digest[7:]).open("wb") as target,
        ):
            shutil.copyfileobj(source, target)


def verify_candidates(candidates, system, version):
    identities = {}
    for service in ("cli", *SERVICES):
        directory = candidates / service
        metadata = json.loads(
            (
                directory / ("metadata.json" if service == "cli" else "candidate.json")
            ).read_text()
        )
        identities[service] = metadata
        if service == "cli":
            name = (
                f"noctiforge-cli-{version}-linux-{system.removesuffix('-linux')}.tar.gz"
            )
            checksum = sha256(directory / name)
            if (
                metadata
                != {
                    "schema_version": 1,
                    "component": "cli",
                    "version": version,
                    "os": "linux",
                    "architecture": system.removesuffix("-linux"),
                    "archive": name,
                    "sha256": checksum,
                }
                or (directory / "SHA256SUMS").read_text() != f"{checksum}  {name}\n"
            ):
                raise Failure("CLI archive metadata/checksum mismatch")
        else:
            if any(
                metadata.get(key) != value
                for key, value in {
                    "service": service,
                    "version": version,
                    "system": system,
                    "os": "linux",
                    "architecture": SYSTEMS[system],
                    "archiveSha256": sha256(directory / "image.tar"),
                }.items()
            ):
                raise Failure("Image metadata/checksum mismatch")
            manifest = (directory / "manifest.json").read_bytes()
            if (
                metadata["manifestDigest"]
                != "sha256:" + hashlib.sha256(manifest).hexdigest()
            ):
                raise Failure("Image manifest mismatch")
            parsed = json.loads(manifest)
            if parsed["config"]["digest"] != metadata["configDigest"]:
                raise Failure("Image config mismatch")
            with tarfile.open(directory / "image.tar") as archive:
                for entry in [
                    {"digest": metadata["manifestDigest"], "size": len(manifest)},
                    parsed["config"],
                    *parsed["layers"],
                ]:
                    copy_blob(archive, entry)
                config = json.load(
                    archive.extractfile("blobs/sha256/" + metadata["configDigest"][7:])
                )
                if (
                    config.get("os") != "linux"
                    or config.get("architecture") != SYSTEMS[system]
                ):
                    raise Failure("OCI config platform mismatch")
    return identities


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["preflight", "native", "qualify"])
    parser.add_argument("--native-root", type=Path)
    parser.add_argument("--system", choices=SYSTEMS)
    tag = parser.add_mutually_exclusive_group(required=True)
    tag.add_argument("--tag")
    tag.add_argument(
        "--test-candidate",
        action="store_true",
        help="derive a matching candidate tag for isolated PR preparation; creates no tag",
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)

    def interrupted(signum, _frame):
        raise Failure(f"Candidate preparation interrupted by signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    result = {
        "schema_version": 1,
        "status": "failed",
        "failure_class": "application",
        "stage": "preflight",
        "ready_for_promotion": False,
    }
    if os.environ.get("GITHUB_RUN_ID"):
        result["workflow_reference"] = (
            f"{os.environ.get('GITHUB_SERVER_URL', 'https://github.com')}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}/attempts/{os.environ['GITHUB_RUN_ATTEMPT']}"
        )
    try:
        version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"][
            "package"
        ]["version"]
        if args.test_candidate:
            args.tag = "v" + version
        if not re.fullmatch(
            r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", args.tag
        ):
            raise RuntimeError("Invalid release tag; expected vMAJOR.MINOR.PATCH")
        if args.tag != "v" + version:
            raise RuntimeError(
                f"Release tag {args.tag} does not match Core version {version}"
            )
        preparation = Preparation(args, result)
        preparation.preflight(version)
        if args.mode == "native":
            preparation.native(version)
        elif args.mode == "qualify":
            preparation.qualify(version)
        result.update(status="passed", failure_class=None, stage="complete")
    # The public command must retain a failed outcome even for malformed evidence.
    except Exception as error:  # noqa: BLE001
        result.update(
            error=str(error), failure_class=getattr(error, "category", "application")
        )
    write_json(args.out / "result.json", result)
    if result["status"] != "passed":
        print(result["error"], file=sys.stderr)
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
