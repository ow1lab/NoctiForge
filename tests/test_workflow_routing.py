"""Actions' event and native-test entrypoints, independent of YAML formatting."""

import fnmatch
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]


def workflows():
    # BaseLoader keeps Actions' `on` key a string rather than YAML 1.1's boolean.
    return [
        yaml.load(path.read_text(), Loader=yaml.BaseLoader)
        for path in sorted((ROOT / ".github/workflows").iterdir())
        if path.suffix in (".yml", ".yaml")
    ]


def accepts(workflow, event, ref=""):
    triggers = workflow["on"]
    if event not in triggers:
        return False
    if event != "push":
        return True
    filters = triggers[event]
    kind, _, name = ref.removeprefix("refs/").partition("/")
    patterns = filters.get({"heads": "branches", "tags": "tags"}[kind], [])
    return any(fnmatch.fnmatchcase(name, pattern) for pattern in patterns)


class WorkflowRoutingTests(unittest.TestCase):
    def test_only_ci_for_pull_requests_and_main_and_only_release_for_version_tags(self):
        loaded = workflows()
        self.assertEqual(len(loaded), 2)
        cases = [
            ("pull_request", "refs/pull/52/merge", ["CI"]),
            ("push", "refs/heads/main", ["CI"]),
            ("push", "refs/heads/feature/example", []),
            ("push", "refs/tags/v0.1.0", ["Release"]),
            ("push", "refs/tags/unrelated", []),
            ("workflow_dispatch", "refs/heads/main", []),
        ]
        for event, ref, expected in cases:
            with self.subTest(event=event, ref=ref):
                self.assertEqual(
                    sorted(w["name"] for w in loaded if accepts(w, event, ref)),
                    expected,
                )

    def test_ci_runs_native_checks_once_per_architecture_without_qualification(self):
        ci = next(w for w in workflows() if w["name"] == "CI")
        self.assertEqual(len(ci["jobs"]), 1)
        job = next(iter(ci["jobs"].values()))
        entries = job["strategy"]["matrix"]["include"]
        self.assertEqual(len(entries), 2)
        self.assertEqual(
            {(entry["system"], entry["runner"]) for entry in entries},
            {
                ("x86_64-linux", "ubuntu-24.04"),
                ("aarch64-linux", "ubuntu-24.04-arm"),
            },
        )
        # The command's behavior is exercised by test_candidate_release's CI
        # entrypoint test; do not constrain shell formatting or argument order.
        self.assertEqual(sum("run" in step for step in job["steps"]), 1)
        self.assertEqual(ci["permissions"], {"contents": "read"})
        self.assertEqual(ci["concurrency"]["cancel-in-progress"], "true")
        release = next(w for w in workflows() if w["name"] == "Release")
        self.assertEqual(release["concurrency"]["cancel-in-progress"], "false")


if __name__ == "__main__":
    unittest.main()
