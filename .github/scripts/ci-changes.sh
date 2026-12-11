#!/usr/bin/env bash
set -euo pipefail

# Compare the PR merge commit to the base branch. Check both sides of renames
# and run the job if Git cannot establish that its inputs are unchanged.
changed() {
    local job=$1
    shift
    if git diff --quiet --no-renames HEAD^1 HEAD -- "$@"; then
        echo "$job=false"
    else
        echo "$job=true"
    fi
}

shared=(
    ':(glob)**/Cargo.toml' ':(glob)**/Cargo.lock' ':(glob)**/build.rs'
    ':(glob)**/rust-toolchain' ':(glob)**/rust-toolchain.toml'
    .cargo/ .config/ .github/actions/ .github/scripts/ .github/workflows/
    .codecov.yml .gitattributes .gitignore .gitmodules .sprocketignore
)

# Check local dependencies with cargo tree -p <package> --target all --edges normal,build.
# Gauntlet, Arena and fuzz targets only enable a subset of the WDL features.
core=(crates/wdl{,-analysis,-ast,-format,-grammar,-lint,-modules}/)
changed gauntlet "${shared[@]}" "${core[@]}" crates/gauntlet/
changed check-fuzz "${shared[@]}" "${core[@]}" fuzz/
changed python "${shared[@]}" python/ pyproject.toml .python-version 'LICENSE-*' \
    crates/{sprocket-py,sprocket-py-macros,wdl-ast,wdl-diagnostics,wdl-grammar}/

# MSRV checks all WDL features. The accessibility and spec checks also build the CLI.
wdl=(crates/wdl/ ':(glob)crates/wdl-*/**' crates/sprocket-test-types/ web-common/)
changed msrv "${shared[@]}" "${wdl[@]}"
changed cli "${shared[@]}" "${wdl[@]}" src/ assets/ migrations/ jsonschemas/
changed nix .github/workflows/nix.yml '*.nix' flake.lock Cargo.lock Cargo.toml
