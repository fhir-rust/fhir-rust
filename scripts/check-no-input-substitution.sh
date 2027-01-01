#!/usr/bin/env bash
# RCA-ENF-7 (spec/rust-checked-arithmetic): production code does not silently
# replace an invalid parse or environment lookup with a fallback/default.
# Genuine absence-only defaults carry `// RCA-IN-3: absent only`.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - "${1:-}" <<'PY'
import pathlib, re, subprocess, sys

sys.dont_write_bytecode = True
sys.path.insert(0, "scripts")
from rust_source import without_test_items

target = sys.argv[1]
if target:
    base = pathlib.Path(target)
    files = sorted(str(p.relative_to(base)) for p in base.rglob("*.rs"))
else:
    base = pathlib.Path(".")
    files = subprocess.check_output(["git", "ls-files", "*.rs"], text=True).splitlines()
pats = [
    (
        "parse-fallback",
        re.compile(
            r"\.parse(?:<[^>]+>|::<[^>]+>)?\(\)[^;{}]*?\.(?:unwrap_or|unwrap_or_default|unwrap_or_else|map_or|map_or_else)\b",
            re.S,
        ),
    ),
    (
        "lookup-ok-fallback",
        re.compile(
            r"(?:env::var|var_os|get|get_param|query)\([^;{}]*?\.ok\(\)[^;{}]*?\.(?:unwrap_or|unwrap_or_default|unwrap_or_else|map_or|map_or_else)\b",
            re.S,
        ),
    ),
    (
        "env-var-fallback",
        re.compile(
            r"env::var\([^;{}]*?\.(?:unwrap_or|unwrap_or_default|unwrap_or_else|map_or|map_or_else)\b",
            re.S,
        ),
    ),
]

failures = []
for f in files:
    parts = f.split("/")
    if any(seg in ("tests", "benches", "examples", "fuzz") for seg in parts):
        continue
    prod = without_test_items((base / f).read_text())
    for label, pat in pats:
        for m in pat.finditer(prod):
            line = prod.count("\n", 0, m.start()) + 1
            prev1 = prod.rfind("\n", 0, m.start())
            prev2 = prod.rfind("\n", 0, max(0, prev1)) if prev1 > 0 else 0
            window = prod[max(0, prev2) : m.end() + 80]
            if "RCA-IN-3: absent only" in window:
                continue
            snippet = " ".join(m.group(0).split())
            failures.append(f"{f}:{line} [{label}]: {snippet}")

if failures:
    for item in failures:
        print(f"FAIL {item}", file=sys.stderr)
    print(
        "FAIL: silent parse/lookup fallback in production code; "
        "separate absent from invalid (RCA-IN-2, RCA-IN-3, RCA-ENF-7).",
        file=sys.stderr,
    )
    sys.exit(1)

print("OK: no unannotated parse or lookup fallback substitutions in production code.")
PY
