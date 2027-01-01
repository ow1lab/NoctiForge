"""Public candidate-release contract tests; command doubles are not qualification."""

import gzip
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
    "version"
]
TAG = "v" + VERSION
COMMAND = [sys.executable, str(ROOT / "scripts/candidate-release.py")]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def put_json(path, value):
    path.write_text(json.dumps(value))


def fixtures(root, system):
    """Minimal valid OCI transports; not executable service fixtures."""
    arch = {"x86_64-linux": "amd64", "aarch64-linux": "arm64"}[system]
    for service in ("artifact", "scheduler", "worker"):
        out = root / ("noctiforge-" + service + "-image")
        out.mkdir(parents=True)
        layer_stream = io.BytesIO()
        with tarfile.open(fileobj=layer_stream, mode="w") as layer_archive:
            info = tarfile.TarInfo("fixture-service")
            info.size = len(service)
            layer_archive.addfile(info, io.BytesIO(service.encode()))
        uncompressed = layer_stream.getvalue()
        layer = gzip.compress(uncompressed, mtime=0)
        config = json.dumps(
            {
                "os": "linux",
                "architecture": arch,
                "rootfs": {
                    "type": "layers",
                    "diff_ids": ["sha256:" + digest(uncompressed)],
                },
            }
        ).encode()
        manifest = json.dumps(
            {
                "schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "config": {
                    "digest": "sha256:" + digest(config),
                    "size": len(config),
                    "mediaType": "application/vnd.oci.image.config.v1+json",
                },
                "layers": [
                    {
                        "digest": "sha256:" + digest(layer),
                        "size": len(layer),
                        "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                    }
                ],
            }
        ).encode()
        with tarfile.open(out / "image.tar", "w") as archive:
            for blob in (config, manifest, layer):
                info = tarfile.TarInfo("blobs/sha256/" + digest(blob))
                info.size = len(blob)
                archive.addfile(info, io.BytesIO(blob))
        (out / "manifest.json").write_bytes(manifest)
        put_json(
            out / "candidate.json",
            {
                "service": service,
                "version": VERSION,
                "system": system,
                "os": "linux",
                "architecture": arch,
                "archiveSha256": digest((out / "image.tar").read_bytes()),
                "manifestDigest": "sha256:" + digest(manifest),
                "configDigest": "sha256:" + digest(config),
                "reference": "localhost/test:" + service,
            },
        )
    cli = root / "noctiforge-cli-archive"
    cli.mkdir()
    name = (
        f"noctiforge-cli-{VERSION}-linux-" + system.removesuffix("-linux") + ".tar.gz"
    )
    (cli / name).write_bytes(b"nonexecutable contract-test archive")
    sha = digest((cli / name).read_bytes())
    put_json(
        cli / "metadata.json",
        {
            "schema_version": 1,
            "component": "cli",
            "version": VERSION,
            "os": "linux",
            "architecture": system.removesuffix("-linux"),
            "archive": name,
            "sha256": sha,
        },
    )
    (cli / "SHA256SUMS").write_text(f"{sha}  {name}\n")


class CandidateReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.work = Path(self.temporary.name)
        self.bin = self.work / "bin"
        self.bin.mkdir()
        for tool in ("nix", "docker", "uname", "git"):
            path = self.bin / tool
            path.write_text(
                "#!"
                + sys.executable
                + "\n"
                + (ROOT / "tests/candidate_tools.py").read_text()
            )
            path.chmod(0o755)
        self.env = dict(
            os.environ, PATH=str(self.bin) + os.pathsep + os.environ["PATH"]
        )

    def native(self, system="x86_64-linux", failure=""):
        source = self.work / ("fixtures-" + system)
        if not source.exists():
            fixtures(source, system)
        out = self.work / system
        env = dict(
            self.env, TEST_SYSTEM=system, FIXTURES=str(source), FAIL_STAGE=failure
        )
        run = subprocess.run(
            COMMAND + ["native", "--tag", TAG, "--system", system, "--out", str(out)],
            cwd=ROOT,
            env=env,
            check=False,
            capture_output=True,
            text=True,
        )
        return run, out

    def test_ci_entrypoint_runs_all_native_checks_without_index_or_e2e(self):
        workflow = yaml.load(
            (ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader
        )
        job = next(iter(workflow["jobs"].values()))
        step = next(step for step in job["steps"] if "run" in step)
        retained = next(
            step["with"]["path"]
            for step in job["steps"]
            if step.get("uses", "").startswith("actions/upload-artifact@")
        )
        (self.work / "scripts").symlink_to(ROOT / "scripts", target_is_directory=True)
        for entry in job["strategy"]["matrix"]["include"]:
            system = entry["system"]
            with self.subTest(system=system):
                source = self.work / ("fixtures-" + system)
                fixtures(source, system)
                run = subprocess.run(
                    ["bash", "-c", step["run"]],
                    cwd=self.work,
                    env=dict(
                        self.env,
                        TEST_SYSTEM=system,
                        FIXTURES=str(source),
                        **{
                            name: value.replace("${{ matrix.system }}", system)
                            for name, value in step["env"].items()
                        },
                    ),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                out = self.work / retained
                try:
                    self.assertEqual(run.returncode, 0, run.stderr)
                    report = json.loads((out / "result.json").read_text())
                    self.assertEqual(report["status"], "passed")
                    self.assertEqual(
                        set(report["checks"]),
                        {
                            "preflight",
                            "flake",
                            "checks",
                            "bundle",
                            "cli-smoke",
                            "artifact-smoke",
                            "core-smoke",
                        },
                    )
                    self.assertTrue(
                        all(v == "passed" for v in report["checks"].values())
                    )
                    self.assertFalse(report["ready_for_promotion"])
                    self.assertFalse((out / "multiarch").exists())
                    self.assertFalse((out / "e2e-candidate.json").exists())
                finally:
                    shutil.rmtree(out, ignore_errors=True)

    def test_pr_preparation_derives_version_without_creating_a_tag(self):
        out = self.work / "preflight"
        run = subprocess.run(
            COMMAND + ["preflight", "--test-candidate", "--out", str(out)],
            cwd=ROOT,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads((out / "result.json").read_text())
        self.assertEqual(result["tag"], TAG)
        self.assertEqual(result["version"], VERSION)
        self.assertFalse(result["ready_for_promotion"])

    def test_native_candidate_retains_exact_archives_and_required_check_outcomes(self):
        run, out = self.native()
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads((out / "result.json").read_text())
        self.assertEqual(result["status"], "passed")
        self.assertEqual(result["system"], "x86_64-linux")
        self.assertEqual(
            set(result["checks"]),
            {
                "preflight",
                "flake",
                "checks",
                "bundle",
                "cli-smoke",
                "artifact-smoke",
                "core-smoke",
            },
        )
        self.assertTrue(all(value == "passed" for value in result["checks"].values()))
        for service in ("artifact", "scheduler", "worker"):
            self.assertEqual(
                (out / "candidates" / service / "image.tar").read_bytes(),
                (
                    self.work
                    / "fixtures-x86_64-linux"
                    / ("noctiforge-" + service + "-image")
                    / "image.tar"
                ).read_bytes(),
            )

    def qualify(self, failure=""):
        out = self.work / "qualified"
        run = subprocess.run(
            COMMAND
            + [
                "qualify",
                "--tag",
                TAG,
                "--native-root",
                str(self.work),
                "--out",
                str(out),
            ],
            cwd=ROOT,
            env=dict(self.env, FAIL_STAGE=failure),
            check=False,
            capture_output=True,
            text=True,
        )
        return run, out

    def test_qualified_candidate_binds_both_native_images_and_exact_e2e_outputs(self):
        for system in ("x86_64-linux", "aarch64-linux"):
            run, _ = self.native(system)
            self.assertEqual(run.returncode, 0, run.stderr)
        run, out = self.qualify()
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads((out / "result.json").read_text())
        self.assertEqual(result["status"], "passed")
        self.assertTrue(result["ready_for_promotion"])
        self.assertEqual(
            result["coverage"],
            {
                "native": ["x86_64-linux", "aarch64-linux"],
                "e2e": "x86_64-linux-sdk-http",
            },
        )
        for service in ("artifact", "scheduler", "worker"):
            identity = result["images"][service]
            index = json.loads((out / identity["index_file"]).read_text())
            inspected = subprocess.run(
                [
                    "skopeo",
                    "inspect",
                    "--raw",
                    "oci:" + str(out / identity["layout"]) + ":candidate",
                ],
                check=False,
                capture_output=True,
            )
            self.assertEqual(inspected.returncode, 0, inspected.stderr)
            self.assertEqual(
                inspected.stdout, (out / identity["index_file"]).read_bytes()
            )
            self.assertEqual(
                [entry["platform"] for entry in index["manifests"]],
                [
                    {"os": "linux", "architecture": "amd64"},
                    {"os": "linux", "architecture": "arm64"},
                ],
            )
            self.assertEqual(
                "sha256:" + digest((out / identity["index_file"]).read_bytes()),
                identity["digest"],
            )
            for entry, system in zip(
                index["manifests"], ("x86_64-linux", "aarch64-linux")
            ):
                tested = json.loads(
                    (
                        self.work / system / "candidates" / service / "candidate.json"
                    ).read_text()
                )
                self.assertEqual(entry["digest"], tested["manifestDigest"])
                original = self.work / system / "candidates" / service / "image.tar"
                self.assertEqual(
                    (
                        out / "native" / system / "candidates" / service / "image.tar"
                    ).read_bytes(),
                    original.read_bytes(),
                )
        self.assertEqual(result["e2e"]["status"], "passed")
        self.assertEqual(
            json.loads(result["e2e"]["harness"]["identity"])["revision"],
            "ca8749ffed386b1ebd9fb1bcb5624a750403c503",
        )
        self.assertTrue((out / "e2e/result.json").is_file())

    def test_failed_checks_and_packaging_never_qualify(self):
        for failure, category in (
            ("dirty", "application"),
            ("checks", "application"),
            ("cli-smoke", "application"),
            ("image-smoke", "application"),
            ("image-environment", "environment/dependency"),
            ("dependency", "environment/dependency"),
        ):
            with self.subTest(failure=failure):
                run, out = self.native(failure=failure)
                self.assertNotEqual(run.returncode, 0)
                report = json.loads((out / "result.json").read_text())
                self.assertEqual(report["status"], "failed")
                self.assertFalse(report["ready_for_promotion"])
                self.assertEqual(report["failure_class"], category)
                self.assertTrue(list(out.glob("*.log")))
                shutil.rmtree(out)

    def test_missing_architecture_blocks_readiness_and_retains_available_bytes(self):
        self.native()
        run, out = self.qualify()
        self.assertNotEqual(run.returncode, 0)
        report = json.loads((out / "result.json").read_text())
        self.assertFalse(report["ready_for_promotion"])
        self.assertIn("Missing native architecture", report["error"])
        self.assertTrue(
            (out / "native/x86_64-linux/candidates/worker/image.tar").is_file()
        )
        self.assertFalse((out / "e2e-candidate.json").exists())

    def test_failed_or_unrelated_e2e_never_qualifies_and_keeps_candidate_bytes(self):
        for system in ("x86_64-linux", "aarch64-linux"):
            self.native(system)
        for failure, category in (
            ("e2e", "application"),
            ("e2e-environment", "environment/dependency"),
            ("e2e-unrelated", "application"),
            ("e2e-unverified", "application"),
            ("e2e-harness", "application"),
            ("e2e-harness-repository", "application"),
            ("e2e-false-success", "application"),
            ("e2e-incomplete", "application"),
        ):
            with self.subTest(failure=failure):
                run, out = self.qualify(failure)
                self.assertNotEqual(run.returncode, 0)
                report = json.loads((out / "result.json").read_text())
                self.assertEqual(report["failure_class"], category)
                self.assertFalse(report["ready_for_promotion"])
                self.assertTrue((out / "multiarch/worker/index.json").is_file())
                self.assertTrue(
                    (out / "native/aarch64-linux/candidates/cli/SHA256SUMS").is_file()
                )
                self.assertTrue((out / "e2e/result.json").is_file())
                shutil.rmtree(out)

    def test_missing_checks_and_modified_archives_block_before_e2e(self):
        for system in ("x86_64-linux", "aarch64-linux"):
            self.native(system)
        arm = self.work / "aarch64-linux"
        report_path = arm / "result.json"
        original = report_path.read_bytes()
        report = json.loads(original)
        del report["checks"]["cli-smoke"]
        put_json(report_path, report)
        run, out = self.qualify()
        self.assertNotEqual(run.returncode, 0)
        self.assertFalse((out / "e2e-candidate.json").exists())
        shutil.rmtree(out)
        report_path.write_bytes(original)
        with (arm / "candidates/worker/image.tar").open("ab") as archive:
            archive.write(b"tampered")
        run, out = self.qualify()
        self.assertNotEqual(run.returncode, 0)
        self.assertIn(
            "checksum mismatch", json.loads((out / "result.json").read_text())["error"]
        )
        self.assertFalse((out / "e2e-candidate.json").exists())

    def test_unbound_native_smokes_cannot_qualify(self):
        for system in ("x86_64-linux", "aarch64-linux"):
            run, _ = self.native(system)
            self.assertEqual(run.returncode, 0, run.stderr)
        for smoke, changes in (
            (
                "artifact-smoke",
                {"status": "failed", "coverage": "wrong", "candidate": {}},
            ),
            (
                "core-smoke",
                {
                    "status": "failed",
                    "coverage": "wrong",
                    "candidates": {},
                    "cliCandidate": {},
                },
            ),
        ):
            path = self.work / "aarch64-linux" / smoke / "result.json"
            original = path.read_bytes()
            for field, value in changes.items():
                with self.subTest(smoke=smoke, field=field):
                    report = json.loads(original)
                    report[field] = value
                    put_json(path, report)
                    run, out = self.qualify()
                    self.assertNotEqual(run.returncode, 0, run.stderr)
                    self.assertFalse((out / "e2e-candidate.json").exists())
                    shutil.rmtree(out)
            path.write_bytes(original)

    def test_mismatched_tag_retains_failure_without_preparing_outputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            out = Path(temporary) / "evidence"
            run = subprocess.run(
                COMMAND + ["preflight", "--tag", "v999.998.997", "--out", str(out)],
                cwd=ROOT,
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(run.returncode, 0)
            result = json.loads((out / "result.json").read_text())
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["failure_class"], "application")
            self.assertIn("does not match", result["error"])
            self.assertFalse((out / "candidates").exists())


if __name__ == "__main__":
    unittest.main()
