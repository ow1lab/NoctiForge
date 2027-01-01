"""External Nix/Docker boundary doubles, shaped by documented public commands.

These supply no real builds, containers, or guest execution.
"""

import json
import os
import sys
from pathlib import Path

args = sys.argv[1:]
mode = os.environ.get("FAIL_STAGE", "")
if Path(sys.argv[0]).name == "git":
    if args == ["diff-index", "--quiet", "HEAD", "--"]:
        sys.exit(1 if mode == "dirty" else 0)
    if args != ["rev-parse", "HEAD"]:
        sys.exit("Unsupported Git boundary command")
    print("1" * 40)
    sys.exit(0)
if Path(sys.argv[0]).name == "uname":
    print(os.environ["TEST_SYSTEM"].removesuffix("-linux"))
    sys.exit(0)
if Path(sys.argv[0]).name == "docker":
    if mode == "cli-smoke":
        sys.exit("broken CLI packaging")
    sys.exit(0)

print("warning: boundary diagnostic on stderr", file=sys.stderr)
if args[0] == "eval":
    if "builtins.currentSystem" in args:
        print(os.environ["TEST_SYSTEM"])
    else:
        print(
            json.dumps(
                [
                    "tests",
                    "smoke",
                    "cli-archive",
                    "release-version",
                    "release-preflight",
                ]
            )
        )
elif args[0] == "build":
    if mode == "checks" and any("checks." in arg for arg in args):
        sys.exit("error: builder failed with exit code 1")
    if mode == "dependency":
        sys.exit(
            "error: unable to download 'https://cache.nixos.org/example': HTTP error 503"
        )
    package = next((arg.rsplit(".", 1)[-1] for arg in args if "packages." in arg), None)
    print(
        json.dumps([{"outputs": {"out": str(Path(os.environ["FIXTURES"]) / package)}}])
        if package
        else "[]"
    )
elif args[0] == "run":
    if ".#release-preflight" in args:
        sys.exit(0)
    results = Path(args[args.index("--results-dir") + 1])
    results.mkdir(parents=True)
    if ".#core-image-smoke" in args:
        images = {
            service: json.loads(
                (
                    Path(args[args.index("--" + service + "-image") + 1])
                    / "candidate.json"
                ).read_text()
            )
            for service in ("artifact", "scheduler", "worker")
        }
        cli = json.loads(
            (Path(args[args.index("--cli-archive") + 1]) / "metadata.json").read_text()
        )
        report = {
            "status": "passed",
            "coverage": "native-core-image-smoke",
            "stage": "complete",
            "candidates": images,
            "cliCandidate": cli,
        }
    elif ".#artifact-image-smoke" in args:
        metadata = json.loads(
            (Path(args[args.index("--image") + 1]) / "candidate.json").read_text()
        )
        report = {
            "status": "passed",
            "coverage": "native-artifact-image-smoke",
            "stage": "complete",
            "candidate": metadata,
        }
    else:
        candidate = json.loads(
            Path(args[args.index("--core-candidate") + 1]).read_text()
        )
        verified = {}
        for service in ("cli", "artifact", "scheduler", "worker"):
            entry = (
                candidate["cli"] if service == "cli" else candidate["images"][service]
            )
            verified[service] = json.loads(
                (
                    Path(entry["directory"])
                    / ("metadata.json" if service == "cli" else "candidate.json")
                ).read_text()
            )
        report = {
            "status": "passed",
            "failure_class": None,
            "cleanup": {"complete": True, "errors": []},
            "sources_unchanged": True,
            "core_candidate": candidate,
            "verified_candidates": verified,
            "coverage": "x86_64-linux-sdk-http",
            "result_reference": str(results / "result.json"),
            "harness": {
                "repository": "https://github.com/ow1lab/noctiforge-e2e",
                "runner_sha256": "a" * 64,
                "identity": json.dumps(
                    {
                        "revision": "ca8749ffed386b1ebd9fb1bcb5624a750403c503",
                        "source_nar_hash": "sha256-test",
                    }
                ),
            },
        }
        if mode == "e2e-incomplete":
            report["cleanup"]["complete"] = False
        if mode == "e2e-harness-repository":
            report["harness"]["repository"] = "https://github.com/test/unrelated"
        if mode == "e2e-harness":
            report["harness"]["identity"] = json.dumps(
                {"revision": "0" * 40, "source_nar_hash": "sha256-test"}
            )
        if mode == "e2e-false-success":
            report["failure_class"] = "environment/dependency"
        if mode == "e2e-unrelated":
            report["core_candidate"]["core_sha"] = "0" * 40
        if mode == "e2e-unverified":
            report["verified_candidates"]["worker"]["manifestDigest"] = (
                "sha256:" + "0" * 64
            )
    if mode == "image-environment":
        report.update(
            status="failed", stage="environment", error="unsupported native daemon"
        )
    if mode in ("image-smoke", "e2e", "e2e-environment"):
        report.update(
            status="failed",
            failure_class="environment/dependency"
            if mode == "e2e-environment"
            else "application",
        )
    (results / "result.json").write_text(json.dumps(report))
    sys.exit(0 if report["status"] == "passed" else 1)
elif args[0] == "flake":
    pass
else:
    sys.exit("Unsupported Nix boundary command " + repr(args))
