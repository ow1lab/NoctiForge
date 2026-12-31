"""Real process signals with external command doubles, NOT qualification."""

import hashlib
import json
import os
import platform
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SMOKE = Path(__file__).with_name("artifact-image-smoke.py")


class ArtifactImageSmokeSignalTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.candidate = self.root / "candidate"
        self.candidate.mkdir()
        archive = b"signal contract fixture, not an OCI image"
        (self.candidate / "image.tar").write_bytes(archive)
        metadata = {
            "service": "artifact",
            "os": "linux",
            "architecture": {"x86_64": "amd64", "aarch64": "arm64"}[platform.machine()],
            "version": "0.1.0",
            "archiveSha256": hashlib.sha256(archive).hexdigest(),
            "manifestDigest": "sha256:" + hashlib.sha256(b"manifest").hexdigest(),
            "configDigest": "sha256:" + "a" * 64,
        }
        (self.candidate / "candidate.json").write_text(json.dumps(metadata))
        self.results = self.root / "smoke"
        self.ready = self.root / "ready"
        self.events = self.root / "events.jsonl"
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for tool in ("skopeo", "docker"):
            executable = bin_dir / tool
            executable.write_text(
                "#!"
                + sys.executable
                + "\n"
                + r"""
import json
import os
import signal
import sys
import time
from pathlib import Path

args = sys.argv[1:]
root = Path(os.environ["SIGNAL_FIXTURE"])
with (root / "events.jsonl").open("a") as events:
    events.write(json.dumps([Path(sys.argv[0]).name, *args]) + "\n")
metadata = json.loads((root / "candidate/candidate.json").read_text())
if args[:2] == ["inspect", "--raw"]:
    sys.stdout.write("manifest")
elif args[:2] == ["image", "inspect"]:
    print(json.dumps([{
        "Id": metadata["configDigest"], "Architecture": metadata["architecture"],
        "Os": "linux", "Config": {"Labels": {"org.opencontainers.image.version": metadata["version"]}},
    }]))
elif args[0] == "port":
    print("127.0.0.1:32768")
elif args[0] == "inspect":
    print("true")
elif args[0] == "exec":
    (root / "ready").touch()
    time.sleep(60)
elif args[0] == "logs":
    # Further cancellation during cleanup must not interrupt resource removal.
    os.kill(os.getppid(), signal.SIGTERM)
    os.kill(os.getppid(), signal.SIGINT)
"""
            )
            executable.chmod(0o755)
        self.env = dict(
            os.environ,
            PATH=str(bin_dir) + os.pathsep + os.environ["PATH"],
            SIGNAL_FIXTURE=str(self.root),
        )
        self.command = [
            sys.executable,
            str(SMOKE),
            "--image",
            str(self.candidate),
            "--results-dir",
            str(self.results),
        ]

    def assert_failed_and_cleaned(self, process):
        stdout, stderr = process.communicate(timeout=20)
        self.assertNotEqual(process.returncode, 0, stdout + stderr)
        self.assertTrue(self.ready.exists(), stderr)
        self.assertTrue((self.results / "result.json").is_file(), stderr)
        evidence = json.loads((self.results / "result.json").read_text())
        self.assertEqual(evidence["status"], "failed")
        self.assertIn("signal 15", evidence["error"])
        self.assertNotIn("cleanupErrors", evidence)
        events = [json.loads(line) for line in self.events.read_text().splitlines()]
        container = next(
            event[event.index("--name") + 1]
            for event in events
            if event[:2] == ["docker", "run"]
        )
        network = next(
            event[-1]
            for event in events
            if event[:3] == ["docker", "network", "create"]
        )
        image = next(
            event[-1] for event in events if event[:3] == ["docker", "image", "inspect"]
        )
        self.assertIn(["docker", "rm", "--force", container], events)
        self.assertIn(["docker", "network", "rm", network], events)
        self.assertIn(["docker", "image", "rm", image], events)

    def start(self, command):
        process = subprocess.Popen(
            command,
            env=self.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(lambda: process.poll() is None and process.kill())
        return process

    def test_sigterm_retains_failure_and_finishes_cleanup_despite_further_signals(self):
        process = self.start(self.command)
        deadline = time.monotonic() + 10
        while (
            not self.ready.exists()
            and process.poll() is None
            and time.monotonic() < deadline
        ):
            time.sleep(0.01)
        self.assertTrue(self.ready.exists())
        process.send_signal(signal.SIGTERM)
        self.assert_failed_and_cleaned(process)

    def test_candidate_parent_timeout_terminates_smoke_and_retains_cleanup_evidence(
        self,
    ):
        # Approved caller seam: actual parent runner, without a 900s CLI wait.
        runner = self.root / "parent.py"
        runner.write_text("""
import argparse
import importlib.util
import subprocess
import sys
from pathlib import Path

spec = importlib.util.spec_from_file_location("candidate", sys.argv[1])
candidate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(candidate)
out = Path(sys.argv[2])
out.mkdir()
preparation = candidate.Preparation(argparse.Namespace(out=out), {})
try:
    preparation.run("artifact-smoke", sys.argv[3:], timeout=5)
except subprocess.TimeoutExpired:
    sys.exit(7)
""")
        process = self.start(
            [
                sys.executable,
                str(runner),
                str(SMOKE.parents[2] / "scripts/candidate-release.py"),
                str(self.root / "parent"),
                *self.command,
            ]
        )
        self.assert_failed_and_cleaned(process)
        self.assertEqual(process.returncode, 7)


if __name__ == "__main__":
    unittest.main()
