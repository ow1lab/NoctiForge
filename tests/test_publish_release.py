"""Publication contract: isolated GitHub API and real Skopeo OCI destinations.

Candidate preparation uses the documented external command doubles, not real
native/E2E qualification. No test contacts GitHub or an official registry.
"""

import hashlib
import http.server
import json
import os
import subprocess
import sys
import threading
import unittest
import urllib.parse
from pathlib import Path

import test_candidate_release as candidate

ROOT = Path(__file__).resolve().parents[1]
VERSION, TAG = candidate.VERSION, candidate.TAG
COMMAND = [sys.executable, str(ROOT / "scripts/publish-release.py")]
RUN = "https://github.com/test/core/actions/runs/123/attempts/1"


class GitHubAPI(http.server.BaseHTTPRequestHandler):
    """GitHub REST releases/assets subset, including drafts and binary downloads."""

    def log_message(self, *_):
        pass

    def reply(self, value, status=200, binary=False):
        data = value if binary else json.dumps(value).encode()
        self.send_response(status)
        self.send_header(
            "Content-Type", "application/octet-stream" if binary else "application/json"
        )
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        path = urllib.parse.urlparse(self.path).path
        if path == f"/repos/test/core/git/ref/tags/{TAG}":
            return self.reply({"object": self.server.tag_object})
        if path == "/repos/test/core/git/tags/" + "a" * 40:
            return self.reply({"object": {"type": "commit", "sha": "1" * 40}})
        if path == "/repos/test/core/releases":
            page = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query).get(
                "page", ["1"]
            )[0]
            return self.reply(
                [self.server.release] if self.server.release and page == "1" else []
            )
        if path == f"/repos/test/core/releases/tags/{TAG}":
            published = self.server.release and not self.server.release["draft"]
            return self.reply(
                self.server.release if published else {"message": "Not Found"},
                200 if published else 404,
            )
        if path == "/repos/test/core/releases/1/assets":
            page = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query).get(
                "page", ["1"]
            )[0]
            return self.reply(list(self.server.assets.values()) if page == "1" else [])
        if path.startswith("/repos/test/core/releases/assets/"):
            return self.reply(
                self.server.bytes[int(path.rsplit("/", 1)[1])], binary=True
            )
        self.reply({"message": "Not Found"}, 404)

    def do_POST(self):
        data = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path == "/repos/test/core/releases":
            self.server.creations += 1
            self.server.release = dict(
                json.loads(data),
                id=1,
                upload_url=self.server.url + "/uploads/1{?name,label}",
            )
            return self.reply(self.server.release, 201)
        if self.path.startswith("/uploads/1?"):
            name = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)[
                "name"
            ][0]
            self.server.upload_attempts.append(name)
            if len(self.server.assets) == self.server.fail_after_uploads:
                return self.reply({"message": "injected upload failure"}, 503)
            if name in self.server.assets:
                return self.reply({"message": "already_exists"}, 422)
            identity = len(self.server.assets) + 1
            asset = {"id": identity, "name": name, "size": len(data)}
            self.server.assets[name] = asset
            self.server.bytes[identity] = data
            return self.reply(asset, 201)
        self.reply({"message": "Not Found"}, 404)

    def do_PATCH(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/repos/test/core/releases/1":
            if not self.server.ignore_publish:
                self.server.release.update(data)
            return self.reply(self.server.release)
        self.reply({"message": "Not Found"}, 404)


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.harness = candidate.CandidateReleaseTests()
        self.harness.setUp()
        self.addCleanup(self.harness.doCleanups)
        self.work = self.harness.work
        (self.work / "images").mkdir()
        self.harness.env.update(
            GITHUB_RUN_ID="123", GITHUB_REPOSITORY="test/core", GITHUB_RUN_ATTEMPT="1"
        )
        for system in ("x86_64-linux", "aarch64-linux"):
            run, _ = self.harness.native(system)
            self.assertEqual(run.returncode, 0, run.stderr)
        run, self.qualified = self.harness.qualify()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.original = json.loads((self.qualified / "result.json").read_text())
        self.api = http.server.ThreadingHTTPServer(("127.0.0.1", 0), GitHubAPI)
        self.api.release, self.api.assets, self.api.bytes = None, {}, {}
        self.api.fail_after_uploads = None
        self.api.upload_attempts = []
        self.api.ignore_publish, self.api.creations = False, 0
        self.api.tag_object = {"type": "commit", "sha": "1" * 40}
        self.api.url = "http://127.0.0.1:" + str(self.api.server_port)
        thread = threading.Thread(target=self.api.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(self.api.server_close)
        self.addCleanup(self.api.shutdown)
        self.attempt = 0
        self.workflow_reference = RUN

    def promote(self, env=None, asset_order=None):
        self.attempt += 1
        out = self.work / ("publication-" + str(self.attempt))
        command = COMMAND
        if asset_order is not None:
            command = [
                sys.executable,
                str(ROOT / "tests/publication_asset_order.py"),
                asset_order,
            ] + COMMAND[1:]
        run = subprocess.run(
            command
            + [
                "--candidate",
                str(self.qualified),
                "--tag",
                TAG,
                "--source-sha",
                "1" * 40,
                "--workflow-reference",
                self.workflow_reference,
                "--repository",
                "test/core",
                "--api-url",
                self.api.url,
                "--registry-prefix",
                "oci:" + str(self.work / "images/noctiforge"),
                "--out",
                str(out),
            ],
            env=dict(env or os.environ, GH_TOKEN="local-test-only"),
            capture_output=True,
            text=True,
            check=False,
        )
        report = (
            json.loads((out / "result.json").read_text())
            if (out / "result.json").exists()
            else {}
        )
        if run.returncode and (out / "commands.log").exists():
            run.stderr += (out / "commands.log").read_text()
        return run, report

    def resolve(self, service, tag):
        return subprocess.run(
            [
                "skopeo",
                "inspect",
                "--raw",
                "oci:"
                + str(self.work / "images/noctiforge")
                + "-"
                + service
                + ":"
                + tag,
            ],
            check=False,
            capture_output=True,
        )

    def test_promotes_exact_archives_and_tested_multiarch_indices_without_rebuild(self):
        run, report = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(report["status"], "passed")
        self.assertFalse(self.api.release["draft"])
        self.assertEqual(
            set(self.api.assets),
            {
                f"noctiforge-cli-{VERSION}-linux-x86_64.tar.gz",
                f"noctiforge-cli-{VERSION}-linux-aarch64.tar.gz",
                "SHA256SUMS",
                "core-release-evidence.json",
            },
        )
        for entry in self.original["cli"].values():
            source = self.qualified / entry["archive"]
            uploaded = self.api.bytes[self.api.assets[source.name]["id"]]
            self.assertEqual(uploaded, source.read_bytes())
        checksums = self.api.bytes[self.api.assets["SHA256SUMS"]["id"]].decode()
        for line in checksums.splitlines():
            checksum, name = line.split("  ")
            self.assertEqual(
                checksum,
                hashlib.sha256(self.api.bytes[self.api.assets[name]["id"]]).hexdigest(),
            )
        for service, image in self.original["images"].items():
            version = self.resolve(service, VERSION)
            latest = self.resolve(service, "latest")
            self.assertEqual(version.returncode, 0, version.stderr)
            self.assertEqual(latest.returncode, 0, latest.stderr)
            self.assertEqual(
                version.stdout, (self.qualified / image["index_file"]).read_bytes()
            )
            self.assertEqual(latest.stdout, version.stdout)
            self.assertEqual(
                "sha256:" + hashlib.sha256(version.stdout).hexdigest(), image["digest"]
            )
            for source in (self.qualified / image["layout"] / "blobs/sha256").iterdir():
                destination = (
                    self.work
                    / ("images/noctiforge-" + service)
                    / "blobs/sha256"
                    / source.name
                )
                self.assertEqual(destination.read_bytes(), source.read_bytes())
            for arch in ("amd64", "arm64"):
                resolved = subprocess.run(
                    [
                        "skopeo",
                        "inspect",
                        "--override-arch",
                        arch,
                        "oci:"
                        + str(self.work / "images/noctiforge")
                        + "-"
                        + service
                        + f":{VERSION}",
                    ],
                    capture_output=True,
                    check=False,
                )
                self.assertEqual(resolved.returncode, 0, resolved.stderr)
                self.assertEqual(json.loads(resolved.stdout)["Architecture"], arch)

    def test_incomplete_unrelated_or_modified_qualification_cannot_touch_destinations(
        self,
    ):
        import shutil

        baseline = self.work / "baseline"
        shutil.copytree(self.qualified, baseline)

        def change(path, edit):
            target = self.qualified / path
            value = json.loads(target.read_text())
            edit(value)
            target.write_text(json.dumps(value))

        cases = [
            ("failed gate", "result.json", lambda r: r.update(status="failed")),
            ("missing gate", "result.json", lambda r: r.pop("ready_for_promotion")),
            (
                "inconsistent gate",
                "result.json",
                lambda r: r.update(failure_class="environment/dependency"),
            ),
            ("unrelated source", "result.json", lambda r: r.update(core_sha="0" * 40)),
            (
                "other producing run",
                "result.json",
                lambda r: r.update(workflow_reference=RUN + "0"),
            ),
            (
                "changed locks",
                "result.json",
                lambda r: r["build_inputs"].update({"flake.lock": "0" * 64}),
            ),
            (
                "missing architecture",
                "result.json",
                lambda r: r["coverage"].update(native=["x86_64-linux"]),
            ),
            (
                "skipped native checks",
                "native/aarch64-linux/result.json",
                lambda r: r["checks"].update(checks="skipped"),
            ),
            (
                "native source",
                "native/aarch64-linux/result.json",
                lambda r: r.update(core_sha="0" * 40),
            ),
            (
                "unrelated native producer",
                "native/aarch64-linux/result.json",
                lambda r: r.update(
                    workflow_reference=RUN.replace("/runs/123/", "/runs/124/")
                ),
            ),
            (
                "missing tested binding",
                "native/aarch64-linux/core-smoke/result.json",
                lambda r: r.pop("candidates"),
            ),
            *[
                (
                    f"{smoke} {field}",
                    f"native/aarch64-linux/{smoke}/result.json",
                    lambda r, field=field, value=value: r.update({field: value}),
                )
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
                )
                for field, value in changes.items()
            ],
            ("failed E2E", "e2e/result.json", lambda r: r.update(status="failed")),
            *[
                (
                    "E2E " + field,
                    "e2e/result.json",
                    lambda r, field=field, value=value: r.update({field: value}),
                )
                for field, value in {
                    "failure_class": "application",
                    "sources_unchanged": False,
                    "coverage": "wrong",
                    "result_reference": "/unrelated/result.json",
                }.items()
            ],
            (
                "wrong harness repository",
                "e2e/result.json",
                lambda r: r["harness"].update(
                    repository="https://github.com/test/unrelated"
                ),
            ),
            (
                "unrelated E2E",
                "e2e/result.json",
                lambda r: r["core_candidate"].update(core_sha="0" * 40),
            ),
            (
                "wrong harness",
                "e2e/result.json",
                lambda r: r["harness"].update(identity='{"revision":"wrong"}'),
            ),
            (
                "unverified E2E outputs",
                "e2e/result.json",
                lambda r: r.pop("verified_candidates"),
            ),
            (
                "incomplete E2E cleanup",
                "e2e/result.json",
                lambda r: r["cleanup"].update(complete=False),
            ),
            (
                "changed index platforms",
                "multiarch/worker/candidate-index.json",
                lambda r: r["manifests"][1]["platform"].update(architecture="amd64"),
            ),
        ]
        for name, path, edit in cases:
            with self.subTest(name=name):
                shutil.rmtree(self.qualified)
                shutil.copytree(baseline, self.qualified)
                change(path, edit)
                run, report = self.promote()
                self.assertNotEqual(run.returncode, 0, run.stderr)
                self.assertEqual(report["stage"], "verify-candidate", run.stderr)
                self.assertIsNone(self.api.release)
                self.assertEqual(list((self.work / "images").iterdir()), [])
        for relative in (
            "e2e/result.json",
            "native/aarch64-linux/result.json",
            f"native/x86_64-linux/candidates/cli/noctiforge-cli-{VERSION}-linux-x86_64.tar.gz",
            "multiarch/artifact/index.json",
        ):
            with self.subTest(missing=relative):
                shutil.rmtree(self.qualified)
                shutil.copytree(baseline, self.qualified)
                (self.qualified / relative).unlink()
                run, report = self.promote()
                self.assertNotEqual(run.returncode, 0, run.stderr)
                self.assertEqual(report["stage"], "verify-candidate", run.stderr)
                self.assertIsNone(self.api.release)
        changed_files = [
            f"native/x86_64-linux/candidates/cli/noctiforge-cli-{VERSION}-linux-x86_64.tar.gz",
            "native/aarch64-linux/candidates/worker/image.tar",
            "multiarch/scheduler/blobs/sha256/"
            + self.original["images"]["scheduler"]["manifests"][1]["digest"][7:],
        ]
        for relative in changed_files:
            with self.subTest(changed=relative):
                shutil.rmtree(self.qualified)
                shutil.copytree(baseline, self.qualified)
                with (self.qualified / relative).open("ab") as output:
                    output.write(b"tampered")
                run, report = self.promote()
                self.assertNotEqual(run.returncode, 0, run.stderr)
                self.assertEqual(report["stage"], "verify-candidate", run.stderr)
                self.assertIsNone(self.api.release)

    def test_identical_retries_preserve_version_outputs(self):
        run, _ = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        before = dict(self.api.bytes)
        identities = {
            service: self.resolve(service, VERSION).stdout
            for service in self.original["images"]
        }
        run, report = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(report["status"], "passed")
        self.assertEqual(self.api.bytes, before)
        for service, original in identities.items():
            self.assertEqual(self.resolve(service, VERSION).stdout, original)
            self.assertEqual(self.resolve(service, "latest").stdout, original)

    def test_conflicting_existing_archive_is_refused_before_any_mutation(self):
        run, _ = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        asset = self.api.assets[f"noctiforge-cli-{VERSION}-linux-x86_64.tar.gz"]
        self.api.bytes[asset["id"]] = b"conflicting published archive"
        before = dict(self.api.bytes)
        run, report = self.promote()
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["stage"], "check-existing-identities")
        self.assertIn("conflict", report["error"].lower())
        self.assertEqual(self.api.bytes, before)

    def test_conflicting_existing_image_is_refused_before_any_mutation(self):
        import shutil

        layout = self.work / "other-index"
        shutil.copytree(self.qualified / "multiarch/worker", layout)
        index = json.loads((layout / "candidate-index.json").read_text())
        index["annotations"] = {"test": "unqualified conflict"}
        data = json.dumps(index).encode()
        digest = hashlib.sha256(data).hexdigest()
        (layout / "blobs/sha256" / digest).write_bytes(data)
        entrypoint = json.loads((layout / "index.json").read_text())
        entrypoint["manifests"][0].update(digest="sha256:" + digest, size=len(data))
        (layout / "index.json").write_text(json.dumps(entrypoint))
        seeded = subprocess.run(
            [
                "skopeo",
                "--insecure-policy",
                "copy",
                "--all",
                "--preserve-digests",
                "oci:" + str(layout) + ":candidate",
                "oci:" + str(self.work / "images/noctiforge-worker") + f":{VERSION}",
            ],
            capture_output=True,
            check=False,
        )
        self.assertEqual(seeded.returncode, 0, seeded.stderr)
        run, report = self.promote()
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["stage"], "check-existing-identities", run.stderr)
        self.assertIn("conflict", report["error"].lower())
        self.assertIsNone(self.api.release)
        self.assertEqual(self.resolve("worker", VERSION).stdout, data)
        self.assertNotEqual(self.resolve("worker", "latest").returncode, 0)

    def test_partial_upload_stays_draft_and_identical_retry_completes(self):
        self.assert_partial_upload_retry("checksum-first")

    def test_partial_upload_checksum_last_stays_draft_and_identical_retry_completes(
        self,
    ):
        self.assert_partial_upload_retry("checksum-last")

    def assert_partial_upload_retry(self, asset_order):
        # Fail at the API boundary only after a successful upload, regardless of name.
        self.api.fail_after_uploads = 1
        run, report = self.promote(asset_order=asset_order)
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["status"], "failed")
        self.assertEqual(report["stage"], "upload-assets")
        self.assertIn("503", report["error"])
        self.assertTrue(self.api.release["draft"])
        self.assertTrue(self.api.assets)
        self.assertEqual(len(self.api.assets), 1)
        self.assertEqual(len(self.api.upload_attempts), 2)
        self.assertNotIn(self.api.upload_attempts[-1], self.api.assets)
        before = dict(self.api.bytes)
        identities = dict(self.api.assets)
        expected = {
            path.name: path.read_bytes()
            for path in (self.work / f"publication-{self.attempt}" / "assets").iterdir()
        }
        for service in self.original["images"]:
            self.assertNotEqual(self.resolve(service, "latest").returncode, 0)
        self.api.fail_after_uploads = None
        run, report = self.promote(asset_order=asset_order)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(report["status"], "passed")
        self.assertFalse(self.api.release["draft"])
        checksum_position = 0 if asset_order == "checksum-first" else -1
        self.assertEqual(self.api.upload_attempts[checksum_position], "SHA256SUMS")
        self.assertEqual(
            self.api.creations, 1, "Retry must recover the existing authenticated draft"
        )
        for name, asset in identities.items():
            self.assertEqual(self.api.assets[name], asset)
        for identity, data in before.items():
            self.assertEqual(self.api.bytes[identity], data)
        self.assertEqual(
            {
                name: self.api.bytes[asset["id"]]
                for name, asset in self.api.assets.items()
            },
            expected,
        )

    def test_partial_registry_alias_failure_is_not_advertised_and_retry_completes(self):
        import shutil

        executable = shutil.which("skopeo")
        wrapper = self.work / "registry-boundary"
        wrapper.mkdir()
        tool = wrapper / "skopeo"
        tool.write_text(
            "#!" + sys.executable + "\nimport os, sys\n"
            "if 'copy' in sys.argv and sys.argv[-1].endswith('-worker:latest'):\n"
            "    sys.exit('injected registry transport failure')\n"
            "os.execv("
            + repr(executable)
            + ", ["
            + repr(executable)
            + "] + sys.argv[1:])\n"
        )
        tool.chmod(0o755)
        run, report = self.promote(
            dict(os.environ, PATH=str(wrapper) + os.pathsep + os.environ["PATH"])
        )
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["stage"], "latest-worker")
        self.assertTrue(self.api.release["draft"])
        self.assertIn("commands.log", report["error"])
        for service in self.original["images"]:
            self.assertEqual(self.resolve(service, VERSION).returncode, 0)
        self.assertEqual(self.resolve("artifact", "latest").returncode, 0)
        self.assertNotEqual(self.resolve("worker", "latest").returncode, 0)
        before = dict(self.api.bytes)
        run, report = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(self.api.bytes, before)
        self.assertFalse(self.api.release["draft"])

    def test_unverified_release_visibility_is_not_success(self):
        self.api.ignore_publish = True
        run, report = self.promote()
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["status"], "failed")
        self.assertTrue(self.api.release["draft"])

    def test_failed_gate_leaves_existing_aliases_and_assets_untouched(self):
        run, _ = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        before = {
            service: self.resolve(service, "latest").stdout
            for service in self.original["images"]
        }
        assets = dict(self.api.bytes)
        evidence = self.qualified / "e2e/result.json"
        report = json.loads(evidence.read_text())
        report["status"] = "failed"
        evidence.write_text(json.dumps(report))
        run, report = self.promote()
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["stage"], "verify-candidate")
        self.assertEqual(self.api.bytes, assets)
        for service, raw in before.items():
            self.assertEqual(self.resolve(service, "latest").stdout, raw)

    def test_same_run_native_attempts_can_qualify_a_later_attempt(self):
        self.workflow_reference = RUN.rsplit("/", 1)[0] + "/2"
        report = self.qualified / "result.json"
        value = json.loads(report.read_text())
        value["workflow_reference"] = self.workflow_reference
        report.write_text(json.dumps(value))
        run, report = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(report["status"], "passed")

    def test_moved_version_source_ref_cannot_publish(self):
        self.api.tag_object = {"type": "commit", "sha": "0" * 40}
        run, report = self.promote()
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(report["stage"], "check-existing-identities")
        self.assertIn("source", report["error"].lower())
        self.assertIsNone(self.api.release)
        self.assertEqual(list((self.work / "images").iterdir()), [])

    def test_annotated_version_ref_resolves_to_qualified_source(self):
        self.api.tag_object = {"type": "tag", "sha": "a" * 40}
        run, report = self.promote()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(report["status"], "passed")
