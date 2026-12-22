#!/usr/bin/env python3
"""Checks that every workspace member inherits the workspace lints.

Each member's `Cargo.toml` must contain:

    [lints]
    workspace = true
"""

import json
import subprocess
import sys

import tomllib


def main() -> int:
    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )

    missing = []
    for package in metadata["packages"]:
        with open(package["manifest_path"], "rb") as f:
            manifest = tomllib.load(f)
        if manifest.get("lints", {}).get("workspace") is not True:
            missing.append(package["manifest_path"])

    if missing:
        print("These manifests must set `[lints] workspace = true`:", file=sys.stderr)
        for path in sorted(missing):
            print(f"  {path}", file=sys.stderr)
        return 1

    print(f"All {len(metadata['packages'])} workspace members inherit workspace lints")
    return 0


if __name__ == "__main__":
    sys.exit(main())
