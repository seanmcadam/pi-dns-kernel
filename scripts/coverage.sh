#!/bin/bash
# Host library coverage for the same test set as CI `test-unit`:
#   cargo llvm-cov --workspace --lib
#   cargo llvm-cov --workspace --lib --features first-boot-setup
# The two feature sets are also merged. The headline totals omit vendor/.
# Requires cargo-llvm-cov and the llvm-tools-preview rustup component.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v cargo-llvm-cov >/dev/null 2>&1 && ! cargo llvm-cov --version >/dev/null 2>&1; then
    echo "cargo-llvm-cov is required (cargo install cargo-llvm-cov)" >&2
    exit 1
fi

IGNORE_VENDOR='(^|/)vendor/'
OUT_DIR="${COVERAGE_OUT_DIR:-target/llvm-cov-report}"
LCOV_OUT="${LCOV_OUT:-lcov.info}"
mkdir -p "$OUT_DIR"

need_python() {
    if ! command -v python3 >/dev/null 2>&1; then
        echo "python3 is required to print the per-crate table" >&2
        exit 1
    fi
}

need_python

run_tests() {
    cargo llvm-cov --workspace --lib --no-report "$@"
}

export_json() {
    local dest="$1"
    shift
    cargo llvm-cov report --json --summary-only --output-path "$dest" "$@"
}

print_file_summary() {
    cargo llvm-cov report --summary-only "$@"
}

# Print totals and a per-crate table from a llvm-cov JSON export.
# Usage: summarize_json <json> <all|workspace|vendor> [title]
summarize_json() {
    python3 - "$1" "$2" "${3:-}" <<'PY'
import json, os, sys
from collections import defaultdict

path, mode, title = sys.argv[1], sys.argv[2], sys.argv[3]
root = os.path.abspath(".")
data = json.load(open(path))["data"][0]

def relpath(filename):
    full = os.path.normpath(filename)
    try:
        return os.path.relpath(full, root)
    except ValueError:
        return full

def keep(rel):
    vendor = rel.startswith("vendor" + os.sep) or rel.startswith("vendor/")
    if mode == "vendor":
        return vendor
    if mode == "workspace":
        return not vendor
    return True

def crate_name(rel):
    parts = rel.replace("\\", "/").split("/")
    if parts[0] == "vendor" and len(parts) > 1:
        return "vendor/" + parts[1]
    if parts[0] == "el0" and len(parts) > 1:
        return "el0/" + parts[1]
    return parts[0]

def pct(covered, count):
    return 100.0 * covered / count if count else 0.0

crates = defaultdict(lambda: {k: [0, 0] for k in ("lines", "regions", "functions")})
totals = {k: [0, 0] for k in ("lines", "regions", "functions")}
for entry in data["files"]:
    rel = relpath(entry["filename"])
    if not keep(rel):
        continue
    crate = crate_name(rel)
    summary = entry["summary"]
    for key in totals:
        covered = summary[key]["covered"]
        count = summary[key]["count"]
        crates[crate][key][0] += covered
        crates[crate][key][1] += count
        totals[key][0] += covered
        totals[key][1] += count

if title:
    print(title)
print(f"{'crate':<22} {'lines':>8} {'regions':>8} {'functions':>10}")
print("-" * 52)
for crate in sorted(crates):
    row = crates[crate]
    print(
        f"{crate:<22} "
        f"{pct(*row['lines']):7.2f}% "
        f"{pct(*row['regions']):7.2f}% "
        f"{pct(*row['functions']):9.2f}%"
    )
print("-" * 52)
print(
    f"{'TOTAL':<22} "
    f"{pct(*totals['lines']):7.2f}% "
    f"{pct(*totals['regions']):7.2f}% "
    f"{pct(*totals['functions']):9.2f}%"
)
print(
    f"counts: lines {totals['lines'][0]}/{totals['lines'][1]}, "
    f"regions {totals['regions'][0]}/{totals['regions'][1]}, "
    f"functions {totals['functions'][0]}/{totals['functions'][1]}"
)
PY
}

markdown_table() {
    python3 - "$1" "$2" "$3" <<'PY'
import json, os, sys
from collections import defaultdict

path, mode, title = sys.argv[1], sys.argv[2], sys.argv[3]
root = os.path.abspath(".")
data = json.load(open(path))["data"][0]

def relpath(filename):
    full = os.path.normpath(filename)
    try:
        return os.path.relpath(full, root)
    except ValueError:
        return full

def keep(rel):
    vendor = rel.startswith("vendor/") or rel.startswith("vendor" + os.sep)
    if mode == "vendor":
        return vendor
    if mode == "workspace":
        return not vendor
    return True

def crate_name(rel):
    parts = rel.replace("\\", "/").split("/")
    if parts[0] == "vendor" and len(parts) > 1:
        return "vendor/" + parts[1]
    if parts[0] == "el0" and len(parts) > 1:
        return "el0/" + parts[1]
    return parts[0]

def pct(covered, count):
    return 100.0 * covered / count if count else 0.0

crates = defaultdict(lambda: {k: [0, 0] for k in ("lines", "regions", "functions")})
totals = {k: [0, 0] for k in ("lines", "regions", "functions")}
for entry in data["files"]:
    rel = relpath(entry["filename"])
    if not keep(rel):
        continue
    crate = crate_name(rel)
    summary = entry["summary"]
    for key in totals:
        covered = summary[key]["covered"]
        count = summary[key]["count"]
        crates[crate][key][0] += covered
        crates[crate][key][1] += count
        totals[key][0] += covered
        totals[key][1] += count

print(f"### {title}")
print()
print("| crate | lines | regions | functions |")
print("| --- | ---: | ---: | ---: |")
for crate in sorted(crates):
    row = crates[crate]
    print(
        f"| `{crate}` | {pct(*row['lines']):.2f}% | "
        f"{pct(*row['regions']):.2f}% | {pct(*row['functions']):.2f}% |"
    )
print(
    f"| **total** | **{pct(*totals['lines']):.2f}%** | "
    f"**{pct(*totals['regions']):.2f}%** | **{pct(*totals['functions']):.2f}%** |"
)
print()
PY
}

measure_one() {
    local name="$1"
    shift
    echo "=== coverage: $name ==="
    cargo llvm-cov clean --workspace
    run_tests "$@"
    export_json "$OUT_DIR/$name.json"
    echo
    echo "--- $name file summary (workspace, vendor omitted) ---"
    print_file_summary --ignore-filename-regex "$IGNORE_VENDOR"
    echo
    summarize_json "$OUT_DIR/$name.json" workspace "--- $name per crate (vendor omitted) ---"
    echo
    summarize_json "$OUT_DIR/$name.json" vendor "--- $name vendored code ---"
    echo
}

measure_one default
measure_one first-boot-setup --features first-boot-setup

echo "=== coverage: merged default + first-boot-setup ==="
cargo llvm-cov clean --workspace
run_tests
run_tests --features first-boot-setup
export_json "$OUT_DIR/merged.json"
export_json "$OUT_DIR/merged-workspace.json" --ignore-filename-regex "$IGNORE_VENDOR"
cargo llvm-cov report --lcov --ignore-filename-regex "$IGNORE_VENDOR" --output-path "$LCOV_OUT"
echo
echo "--- merged file summary (workspace, vendor omitted) ---"
print_file_summary --ignore-filename-regex "$IGNORE_VENDOR"
echo
summarize_json "$OUT_DIR/merged.json" workspace "--- merged per crate (vendor omitted) ---"
echo
summarize_json "$OUT_DIR/merged.json" vendor "--- merged vendored code ---"
echo
echo "Wrote $LCOV_OUT"

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
        echo "## Host library coverage"
        echo
        echo "Same test set as \`test-unit\`: \`cargo llvm-cov --workspace --lib\`, default and \`--features first-boot-setup\`, then merged."
        echo
        echo "Headline totals omit \`vendor/\`. The kernel binary and board drivers are outside this host \`--lib\` set."
        echo
        markdown_table "$OUT_DIR/default.json" workspace "Default features"
        markdown_table "$OUT_DIR/first-boot-setup.json" workspace "first-boot-setup"
        markdown_table "$OUT_DIR/merged.json" workspace "Merged"
        markdown_table "$OUT_DIR/merged.json" vendor "Vendored embedded-sdmmc (merged, reported separately)"
    } >> "$GITHUB_STEP_SUMMARY"
fi
