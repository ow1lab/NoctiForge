"""Run the real publisher with a controlled assets-directory iteration order."""

import runpy
import sys
from pathlib import Path

order = sys.argv[1]
sys.argv = sys.argv[2:]
original_iterdir = Path.iterdir


def ordered_assets(path):
    paths = original_iterdir(path)
    if path.name == "assets":
        return iter(
            sorted(
                paths,
                key=lambda entry: (
                    (entry.name != "SHA256SUMS")
                    if order == "checksum-first"
                    else (entry.name == "SHA256SUMS"),
                    entry.name,
                ),
            )
        )
    return paths


Path.iterdir = ordered_assets
runpy.run_path(sys.argv[0], run_name="__main__")
