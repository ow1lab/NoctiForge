"""Command-boundary regressions for the public smoke CLI, NOT image qualification.

Docker's internal-network port behavior is taken from both native CI command
logs in run 52952382926 (Docker daemon 28.0.4). Stop at readiness deliberately:
no simulated RPC or successful qualification result is produced by these tests.
"""

import hashlib
import json
import platform
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


SMOKE = Path(__file__).with_name("artifact-image-smoke.py")


class ReadinessReached(RuntimeError):
    """Stop before attempting to qualify a simulated candidate."""


class ArtifactImageSmokeNetworkTest(unittest.TestCase):
    def test_host_rpc_port_is_discovered_before_loopback_readiness(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            candidate = root / "candidate"
            candidate.mkdir()
            archive = b"command-boundary fixture, not an OCI image"
            raw_manifest = b"command-boundary manifest fixture"
            (candidate / "image.tar").write_bytes(archive)
            metadata = {
                "service": "artifact",
                "os": "linux",
                "architecture": {"x86_64": "amd64", "aarch64": "arm64"}[
                    platform.machine()
                ],
                "version": "0.1.0",
                "archiveSha256": hashlib.sha256(archive).hexdigest(),
                "manifestDigest": "sha256:"
                + hashlib.sha256(raw_manifest).hexdigest(),
                "configDigest": "sha256:" + "a" * 64,
            }
            (candidate / "candidate.json").write_text(json.dumps(metadata))
            results = root / "results"
            internal_network = False
            published = False

            def command_boundary(command, **kwargs):
                nonlocal internal_network, published
                stdout, stderr, status = b"", b"", 0
                if command[:3] == ["skopeo", "inspect", "--raw"]:
                    stdout = raw_manifest
                elif command[:2] == ["skopeo", "copy"]:
                    pass
                elif command[:2] == ["docker", "info"]:
                    pass
                elif command[:3] == ["docker", "image", "inspect"]:
                    stdout = json.dumps(
                        [
                            {
                                "Id": metadata["configDigest"],
                                "Architecture": metadata["architecture"],
                                "Os": "linux",
                                "Config": {
                                    "Labels": {
                                        "org.opencontainers.image.version": "0.1.0"
                                    }
                                },
                            }
                        ]
                    ).encode()
                elif command[:3] == ["docker", "network", "create"]:
                    internal_network = "--internal" in command
                elif command[:2] == ["docker", "run"]:
                    self.assertIn("--network", command)
                    self.assertEqual(
                        command[command.index("--publish") + 1],
                        "127.0.0.1::50051",
                    )
                    self.assertEqual(
                        command[command.index("--health-listen") + 1],
                        "127.0.0.1:51051",
                    )
                    published = True
                elif command[:2] == ["docker", "port"]:
                    self.assertTrue(published)
                    if internal_network:
                        status = 1
                        stderr = b"no public port '50051/tcp' published\n"
                    else:
                        stdout = b"127.0.0.1:32768\n"
                elif command[:2] == ["docker", "inspect"]:
                    stdout = b"true\n"
                elif command[:2] == ["docker", "exec"]:
                    self.assertEqual(command[-1], "http://127.0.0.1:51051/readyz")
                    raise ReadinessReached(
                        "loopback readiness reached after RPC port discovery"
                    )
                elif command[:2] in (["docker", "logs"], ["docker", "rm"]):
                    pass
                elif command[:3] in (
                    ["docker", "network", "rm"], ["docker", "image", "rm"]
                ):
                    pass
                else:
                    self.fail(f"unexpected boundary command: {command}")
                return subprocess.CompletedProcess(command, status, stdout, stderr)

            with (
                patch("subprocess.run", side_effect=command_boundary),
                patch(
                    "sys.argv",
                    [
                        str(SMOKE), "--image", str(candidate),
                        "--results-dir", str(results),
                    ],
                ),
                self.assertRaisesRegex(ReadinessReached, "loopback readiness reached"),
            ):
                runpy.run_path(str(SMOKE), run_name="__main__")
            evidence = json.loads((results / "result.json").read_text())
            self.assertEqual(evidence["status"], "failed")
            self.assertEqual(evidence["stage"], "application")
            self.assertNotIn("cleanupErrors", evidence)


if __name__ == "__main__":
    unittest.main()
