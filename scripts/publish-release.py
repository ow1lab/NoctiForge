#!/usr/bin/env python3
"""Promote a qualified, authenticated Core candidate without rebuilding it.

The caller authenticates the producing workflow/artifact and supplies its trusted
source SHA and run/attempt URL. The tag workflow downloads only its own run.
"""

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location(
    "candidate_release", ROOT / "scripts/candidate-release.py"
)
candidate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(candidate)


def load(path):
    return json.loads(path.read_text())


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def verify_qualification(root, args):
    """Recheck retained bytes and every required native/E2E binding offline."""
    require(
        not any(path.is_symlink() for path in root.rglob("*")),
        "Candidate contains symlinks",
    )
    report = load(root / "result.json")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    require(
        re.fullmatch(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", args.tag)
        and args.tag == "v" + version,
        "Release tag does not match authoritative Core version",
    )
    require(
        re.fullmatch(r"[0-9a-f]{40}", args.source_sha),
        "Invalid trusted Core source SHA",
    )
    require(
        report.get("schema_version") == 1
        and report.get("status") == "passed"
        and report.get("ready_for_promotion") is True
        and report.get("failure_class") is None
        and report.get("stage") == "complete",
        "Candidate is not completely qualified for promotion",
    )
    bindings = {
        "tag": args.tag,
        "version": version,
        "core_sha": args.source_sha,
        "workflow_reference": args.workflow_reference,
        "build_inputs": {
            name: candidate.sha256(ROOT / name)
            for name in (
                "Cargo.toml",
                "Cargo.lock",
                "flake.lock",
                "rust-toolchain.toml",
            )
        },
    }
    require(
        all(report.get(key) == value for key, value in bindings.items()),
        "Candidate source/tag/build inputs/producing workflow mismatch",
    )
    require(
        report.get("coverage")
        == {"native": list(candidate.SYSTEMS), "e2e": "x86_64-linux-sdk-http"},
        "Incomplete native/E2E coverage",
    )
    require(
        re.fullmatch(
            r"https://[^/]+/"
            + re.escape(args.repository)
            + r"/actions/runs/[1-9][0-9]*/attempts/[1-9][0-9]*",
            args.workflow_reference,
        ),
        "Invalid trusted producing workflow reference",
    )
    producing_run, producing_attempt = args.workflow_reference.rsplit("/attempts/", 1)
    identities = {}
    cli = {}
    for system in candidate.SYSTEMS:
        directory = root / "native" / system
        native = load(directory / "result.json")
        require(
            native.get("schema_version") == 1
            and native.get("status") == "passed"
            and native.get("failure_class") is None
            and native.get("stage") == "complete"
            and native.get("system") == system
            and all(
                native.get(key) == value
                for key, value in bindings.items()
                if key != "workflow_reference"
            )
            and re.fullmatch(
                re.escape(producing_run) + r"/attempts/[1-9][0-9]*",
                native.get("workflow_reference", ""),
            )
            and int(native["workflow_reference"].rsplit("/", 1)[1])
            <= int(producing_attempt)
            and native.get("checks")
            == dict.fromkeys(candidate.NATIVE_CHECKS, "passed"),
            "Missing, unrelated or failed native checks: " + system,
        )
        verified = candidate.verify_candidates(
            directory / "candidates", system, version
        )
        identities[system] = verified
        require(
            native.get("candidates") == verified,
            "Native tested output mismatch: " + system,
        )
        artifact = load(directory / "artifact-smoke/result.json")
        core = load(directory / "core-smoke/result.json")
        require(
            artifact.get("status") == "passed"
            and artifact.get("coverage") == "native-artifact-image-smoke"
            and artifact.get("candidate") == verified["artifact"],
            "Artifact smoke binding mismatch: " + system,
        )
        require(
            core.get("status") == "passed"
            and core.get("coverage") == "native-core-image-smoke"
            and core.get("candidates")
            == {service: verified[service] for service in candidate.SERVICES}
            and core.get("cliCandidate") == verified["cli"],
            "Core smoke binding mismatch: " + system,
        )
        cli[system] = {
            "archive": f"native/{system}/candidates/cli/" + verified["cli"]["archive"],
            "sha256": verified["cli"]["sha256"],
        }
    require(report.get("cli") == cli, "Qualified CLI identities mismatch")
    require(
        set(report.get("images", {})) == set(candidate.SERVICES),
        "Missing or extra service images",
    )
    for service in candidate.SERVICES:
        image = report["images"][service]
        relative = "multiarch/" + service
        require(
            image.get("layout") == relative
            and image.get("index_file") == relative + "/candidate-index.json",
            "Unexpected OCI layout path: " + service,
        )
        layout = root / relative
        index_bytes = (layout / "candidate-index.json").read_bytes()
        digest = "sha256:" + hashlib.sha256(index_bytes).hexdigest()
        entries = []
        for system, arch in candidate.SYSTEMS.items():
            manifest_path = (
                root / "native" / system / "candidates" / service / "manifest.json"
            )
            manifest = load(manifest_path)
            entry = {
                "mediaType": manifest["mediaType"],
                "digest": identities[system][service]["manifestDigest"],
                "size": manifest_path.stat().st_size,
                "platform": {"os": "linux", "architecture": arch},
            }
            entries.append(entry)
            for blob in (entry, manifest["config"], *manifest["layers"]):
                path = layout / "blobs/sha256" / blob["digest"][7:]
                require(
                    candidate.sha256(path) == blob["digest"][7:]
                    and path.stat().st_size == blob["size"],
                    "Qualified OCI blob changed: " + service,
                )
        require(
            load(layout / "candidate-index.json")
            == {
                "schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.index.v1+json",
                "manifests": entries,
            }
            and image.get("digest") == digest
            and image.get("manifests") == entries,
            "Index does not contain exactly the natively tested architecture images: "
            + service,
        )
        require(
            (layout / "blobs/sha256" / digest[7:]).read_bytes() == index_bytes
            and load(layout / "oci-layout") == {"imageLayoutVersion": "1.0.0"}
            and load(layout / "index.json")
            == {
                "schemaVersion": 2,
                "manifests": [
                    {
                        "mediaType": "application/vnd.oci.image.index.v1+json",
                        "digest": digest,
                        "size": len(index_bytes),
                        "annotations": {
                            "org.opencontainers.image.ref.name": "candidate"
                        },
                    }
                ],
            },
            "OCI entrypoint/index blob mismatch: " + service,
        )
    descriptor = load(root / "e2e-candidate.json")
    x86 = identities["x86_64-linux"]
    require(
        set(descriptor) == {"schema_version", "core_sha", "version", "cli", "images"}
        and descriptor.get("schema_version") == 1
        and descriptor.get("core_sha") == args.source_sha
        and descriptor.get("version") == version
        and descriptor.get("cli", {}).get("sha256") == x86["cli"]["sha256"]
        and set(descriptor.get("images", {})) == set(candidate.SERVICES),
        "Unrelated E2E descriptor",
    )
    # Absolute original-host paths are evidence, not paths to reopen after transport.
    original_cli = Path(descriptor["cli"]["directory"])
    original_candidates = original_cli.parent
    require(
        original_cli.is_absolute()
        and original_cli.name == "cli"
        and original_candidates.as_posix().endswith("/native/x86_64-linux/candidates"),
        "Unexpected E2E candidate paths",
    )
    for service in candidate.SERVICES:
        require(
            descriptor["images"][service]
            == {
                "directory": str(original_candidates / service),
                "archive_sha256": x86[service]["archiveSha256"],
                "manifest_digest": x86[service]["manifestDigest"],
            },
            "E2E image descriptor binding mismatch: " + service,
        )
    e2e = load(root / "e2e/result.json")
    require(
        e2e.get("status") == "passed"
        and e2e.get("failure_class") is None
        and e2e.get("cleanup") == {"complete": True, "errors": []}
        and e2e.get("sources_unchanged") is True
        and e2e.get("core_candidate") == descriptor
        and e2e.get("verified_candidates") == x86
        and e2e.get("coverage") == "x86_64-linux-sdk-http",
        "E2E is incomplete or unrelated to tested outputs",
    )
    harness = e2e.get("harness") or {}
    identity = json.loads(harness.get("identity") or "{}")
    expected_harness = {
        "repository": "https://github.com/ow1lab/noctiforge-e2e",
        "revision": candidate.E2E_REVISION,
    }
    require(
        report.get("e2e_requested") == expected_harness
        and harness.get("repository") == expected_harness["repository"]
        and identity.get("revision") == candidate.E2E_REVISION
        and identity.get("source_nar_hash")
        and re.fullmatch(r"[0-9a-f]{64}", harness.get("runner_sha256", ""))
        and e2e.get("result_reference")
        == str(original_candidates.parents[2] / "e2e/result.json"),
        "Missing or unrelated pinned E2E harness/result reference",
    )
    summary = {
        key: e2e.get(key)
        for key in (
            "status",
            "failure_class",
            "coverage",
            "harness",
            "result_reference",
        )
    }
    summary["retained_result"] = "e2e/result.json"
    require(
        report.get("e2e") == summary, "E2E summary does not match retained evidence"
    )
    return report


class GitHub:
    def __init__(self, args):
        self.base = args.api_url.rstrip("/") + "/repos/" + args.repository
        self.token = os.environ.get("GH_TOKEN", "")
        require(self.token, "GH_TOKEN is required for release publication")

    def request(self, method, url, value=None, binary=False):
        data = (
            value
            if isinstance(value, bytes)
            else (json.dumps(value).encode() if value is not None else None)
        )
        request = urllib.request.Request(
            url,
            data=data,
            method=method,
            headers={
                "Authorization": "Bearer " + self.token,
                "Accept": "application/octet-stream"
                if binary
                else "application/vnd.github+json",
                "Content-Type": "application/octet-stream"
                if isinstance(value, bytes)
                else "application/json",
                "X-GitHub-Api-Version": "2022-11-28",
                "User-Agent": "NoctiForge-Core-release",
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=120) as response:
                content = response.read()
        except urllib.error.HTTPError as error:
            raise RuntimeError(
                f"GitHub {method} {url}: HTTP {error.code}: {error.read().decode(errors='replace')}"
            ) from error
        return content if binary else json.loads(content)

    def release(self, tag):
        # The published-tag endpoint alone cannot recover an interrupted draft.
        found = []
        page = 1
        while True:
            batch = self.request(
                "GET", f"{self.base}/releases?per_page=100&page={page}"
            )
            found.extend(release for release in batch if release.get("tag_name") == tag)
            if len(batch) < 100:
                break
            page += 1
        require(
            len(found) <= 1,
            "Multiple releases/drafts for the version; manual investigation required",
        )
        return found[0] if found else None

    def verify_tag_source(self, tag, source_sha):
        target = self.request("GET", self.base + "/git/ref/tags/" + tag)["object"]
        for _ in range(10):
            require(
                re.fullmatch(r"[0-9a-f]{40}", target.get("sha", "")),
                "Invalid version source ref identity",
            )
            if target.get("type") == "commit":
                require(
                    target["sha"] == source_sha,
                    "Version tag source differs from qualified Core source",
                )
                return
            require(
                target.get("type") == "tag",
                "Version source ref does not resolve to a commit",
            )
            target = self.request("GET", self.base + "/git/tags/" + target["sha"])[
                "object"
            ]
        raise RuntimeError("Version source ref has too many annotated tag indirections")

    def assets(self, identity):
        assets = []
        page = 1
        while True:
            batch = self.request(
                "GET",
                f"{self.base}/releases/{identity}/assets?per_page=100&page={page}",
            )
            assets.extend(batch)
            if len(batch) < 100:
                return assets
            page += 1

    def download(self, asset):
        return self.request(
            "GET", self.base + "/releases/assets/" + str(asset["id"]), binary=True
        )


class Publication:
    def __init__(self, args, result):
        self.args, self.result = args, result
        self.root, self.out = args.candidate.resolve(), args.out.resolve()

    def run(self, command):
        with (self.out / "commands.log").open("a") as log:
            log.write(json.dumps(command) + "\n")
            process = subprocess.run(
                command, capture_output=True, timeout=900, check=False
            )
            log.write(process.stdout.decode(errors="replace"))
            log.write(process.stderr.decode(errors="replace"))
        return process

    def reference(self, service, tag):
        return self.args.registry_prefix + "-" + service + ":" + tag

    def inspect(self, reference):
        if reference.startswith("oci:"):
            layout, tag = reference[4:].rsplit(":", 1)
            path = Path(layout) / "index.json"
            if not path.exists() or not any(
                item.get("annotations", {}).get("org.opencontainers.image.ref.name")
                == tag
                for item in load(path)["manifests"]
            ):
                return None
        process = self.run(["skopeo", "inspect", "--raw", reference])
        if process.returncode:
            diagnostic = process.stderr.decode(errors="replace")
            if re.search(r"manifest unknown|name unknown", diagnostic, re.IGNORECASE):
                return None
            raise RuntimeError(f"Cannot resolve {reference}: {diagnostic}")
        return process.stdout

    def copy(self, source, target):
        process = self.run(
            [
                "skopeo",
                "--insecure-policy",
                "copy",
                "--all",
                "--preserve-digests",
                source,
                target,
            ]
        )
        require(
            process.returncode == 0,
            f"OCI promotion to {target} failed; see commands.log",
        )

    def publish(self):
        report = verify_qualification(self.root, self.args)
        self.result.update(
            tag=report["tag"],
            core_sha=report["core_sha"],
            workflow_reference=report["workflow_reference"],
            repository=self.args.repository,
            registry_prefix=self.args.registry_prefix,
            cli=report["cli"],
            images={
                service: image["digest"] for service, image in report["images"].items()
            },
        )
        self.result["stage"] = "prepare-assets"
        assets = self.out / "assets"
        assets.mkdir()
        checksums = []
        for entry in report["cli"].values():
            source = self.root / entry["archive"]
            shutil.copyfile(source, assets / source.name)
            checksums.append(f"{entry['sha256']}  {source.name}\n")
        (assets / "SHA256SUMS").write_text("".join(sorted(checksums)))
        evidence = {
            key: report[key]
            for key in (
                "schema_version",
                "tag",
                "version",
                "core_sha",
                "build_inputs",
                "workflow_reference",
                "coverage",
                "cli",
                "images",
                "e2e",
            )
        }
        candidate.write_json(assets / "core-release-evidence.json", evidence)
        files = {path.name: path.read_bytes() for path in assets.iterdir()}
        api = GitHub(self.args)
        self.result["stage"] = "check-existing-identities"
        api.verify_tag_source(self.args.tag, self.args.source_sha)
        release = api.release(self.args.tag)
        existing_assets = {}
        if release is not None:
            require(
                release.get("tag_name") == self.args.tag
                and release.get("target_commitish") == self.args.source_sha,
                "Existing GitHub Release source/tag conflict",
            )
            listed = api.assets(release["id"])
            existing_assets = {asset["name"]: asset for asset in listed}
            require(
                len(existing_assets) == len(listed)
                and set(existing_assets).issubset(files),
                "Existing release has unexpected or duplicate assets; refusing replacement",
            )
            for name, asset in existing_assets.items():
                require(
                    api.download(asset) == files[name],
                    "Existing release asset conflict: " + name,
                )
            require(
                release.get("draft") is True or set(existing_assets) == set(files),
                "Existing advertised release is incomplete; manual investigation required",
            )
        versions = {}
        for service, image in report["images"].items():
            raw = self.inspect(self.reference(service, report["version"]))
            require(
                raw is None or raw == (self.root / image["index_file"]).read_bytes(),
                "Existing version image identity conflict: " + service,
            )
            versions[service] = raw
        if release is not None and release.get("draft") is not True:
            require(
                all(value is not None for value in versions.values()),
                "Existing advertised release is missing version images; manual investigation required",
            )
        if release is None:
            release = api.request(
                "POST",
                api.base + "/releases",
                {
                    "tag_name": self.args.tag,
                    "target_commitish": self.args.source_sha,
                    "name": "Core " + report["version"],
                    "draft": True,
                    "body": "Qualified Core CLI and Linux amd64/arm64 service images. Native smoke on both architectures; full SDK/HTTP E2E on x86-64 only. See core-release-evidence.json. Use same-release Core components; v0 alone is not cross-release compatibility. Extensions release independently.",
                },
            )
        self.result["release_id"] = release["id"]
        self.result["stage"] = "upload-assets"
        for name, data in files.items():
            if name not in existing_assets:
                api.request(
                    "POST",
                    release["upload_url"].split("{", 1)[0]
                    + "?"
                    + urllib.parse.urlencode({"name": name}),
                    data,
                )
        for service, image in report["images"].items():
            self.result["stage"] = "version-" + service
            if versions[service] is None:
                # Recheck at the write boundary too; writers must still be serialized.
                current = self.inspect(self.reference(service, report["version"]))
                require(
                    current is None
                    or current == (self.root / image["index_file"]).read_bytes(),
                    "Version image conflict appeared during publication: " + service,
                )
                if current is None:
                    self.copy(
                        "oci:" + str(self.root / image["layout"]) + ":candidate",
                        self.reference(service, report["version"]),
                    )
            require(
                self.inspect(self.reference(service, report["version"]))
                == (self.root / image["index_file"]).read_bytes(),
                "Published version digest differs: " + service,
            )
        self.result["stage"] = "verify-assets"
        uploaded = api.assets(release["id"])
        require(
            len(uploaded) == len(files)
            and {asset["name"] for asset in uploaded} == set(files),
            "Published release asset set is incomplete or unexpected",
        )
        for asset in uploaded:
            require(
                api.download(asset) == files[asset["name"]],
                "Published asset differs: " + asset["name"],
            )
        self.result["stage"] = "verify-source-before-aliases"
        api.verify_tag_source(self.args.tag, self.args.source_sha)
        for service, image in report["images"].items():
            self.result["stage"] = "latest-" + service
            self.copy(
                self.reference(service, report["version"]),
                self.reference(service, "latest"),
            )
            require(
                self.inspect(self.reference(service, "latest"))
                == (self.root / image["index_file"]).read_bytes(),
                "Published latest digest differs: " + service,
            )
        self.result["stage"] = "verify-all-aliases"
        for service, image in report["images"].items():
            for tag in (report["version"], "latest"):
                require(
                    self.inspect(self.reference(service, tag))
                    == (self.root / image["index_file"]).read_bytes(),
                    "Final version/latest verification failed: " + service + ":" + tag,
                )
        self.result["stage"] = "publish-release"
        api.verify_tag_source(self.args.tag, self.args.source_sha)
        if release.get("draft") is True:
            api.request(
                "PATCH",
                api.base + "/releases/" + str(release["id"]),
                {"draft": False, "make_latest": "true"},
            )
        visible = api.release(self.args.tag)
        require(
            visible is not None
            and visible.get("id") == release["id"]
            and visible.get("draft") is False,
            "GitHub Release visibility could not be verified; inspect the retained draft/release before retry",
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--workflow-reference", required=True)
    parser.add_argument("--repository", required=True)
    parser.add_argument(
        "--registry-prefix",
        required=True,
        help="docker://ghcr.io/ow1lab/noctiforge, or an isolated oci:<path> prefix",
    )
    parser.add_argument("--api-url", default="https://api.github.com")
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    result = {"schema_version": 1, "status": "failed", "stage": "verify-candidate"}

    def interrupted(signum, _frame):
        raise RuntimeError(
            f"Publication interrupted by signal {signum}; inspect destinations before retry"
        )

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    try:
        Publication(args, result).publish()
        result.update(status="passed", stage="complete")
    # Malformed evidence and transport failures retain a failed partial outcome.
    except Exception as error:  # noqa: BLE001
        result["error"] = str(error)
        print(
            f"Publication failed at {result['stage']}: {error}. Partial state may remain; retry the identical retained candidate, never overwrite conflicts.",
            file=sys.stderr,
        )
    candidate.write_json(args.out / "result.json", result)
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
