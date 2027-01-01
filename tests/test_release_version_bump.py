"""The documented two-file version bump must preserve the required contract check."""

import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class ReleaseVersionBumpTests(unittest.TestCase):
    def test_bumped_workspace_passes_candidate_and_publication_contracts(self):
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary)
            # Same inputs as nix/system.nix's candidate-release-contract check.
            for directory in ("scripts", "tests", "nix/tests", ".github/workflows"):
                shutil.copytree(ROOT / directory, source / directory)
            # Do not recursively run this orchestration test inside its own copy.
            (source / "tests" / Path(__file__).name).unlink()
            for name in (
                "Cargo.toml",
                "Cargo.lock",
                "flake.lock",
                "rust-toolchain.toml",
            ):
                shutil.copyfile(ROOT / name, source / name)
            manifest = source / "Cargo.toml"
            version = tomllib.loads(manifest.read_text())["workspace"]["package"][
                "version"
            ]
            major, minor, patch = map(int, version.split("."))
            bumped = f"{major}.{minor}.{patch + 1}"
            manifest.write_text(
                manifest.read_text().replace(
                    f'version = "{version}"', f'version = "{bumped}"', 1
                )
            )
            lock = source / "Cargo.lock"
            lock_text = lock.read_text()
            for package in tomllib.loads(lock_text)["package"]:
                if "source" not in package:
                    old = f'name = "{package["name"]}"\nversion = "{version}"'
                    self.assertIn(old, lock_text)
                    lock_text = lock_text.replace(old, old.replace(version, bumped), 1)
            lock.write_text(lock_text)
            self.assertEqual(
                tomllib.loads(manifest.read_text())["workspace"]["package"]["version"],
                bumped,
            )
            self.assertTrue(
                re.search(
                    r'^version = "' + re.escape(bumped) + '"$', lock_text, re.MULTILINE
                )
            )
            for suite in ("tests", "nix/tests"):
                run = subprocess.run(
                    [sys.executable, "-m", "unittest", "discover", "-s", suite, "-v"],
                    cwd=source,
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=600,
                )
                self.assertEqual(run.returncode, 0, run.stdout + run.stderr)


if __name__ == "__main__":
    unittest.main()
