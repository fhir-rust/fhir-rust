#!/usr/bin/env bash
# RCA-ENF-5 (spec/rust-checked-arithmetic): production code does not saturate,
# wrap, discard overflow, or unwrap checked_* results. Test, bench, example
# and fuzz code is excluded.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - "${1:-}" <<'PY'
import pathlib, re, subprocess, sys

sys.dont_write_bytecode = True
sys.path.insert(0, "scripts")
from rust_source import strip_comments_and_strings, without_test_items

target = sys.argv[1]
if target:
    root = pathlib.Path(target)
    files = sorted(str(p.relative_to(root)) for p in root.rglob("*.rs"))
    base = root
else:
    files = subprocess.check_output(["git", "ls-files", "*.rs"], text=True).splitlines()
    base = pathlib.Path(".")

SAT_RE = re.compile(r"\b(?:saturating|wrapping|overflowing)_[A-Za-z0-9_]+\b")
CHECKED_RE = re.compile(r"\bchecked_[A-Za-z0-9_]+\s*\(")
UNWRAP_RE = re.compile(r"\s*\.(unwrap|expect|unwrap_unchecked|unwrap_or_default)\b")

failures = []
for f in files:
    parts = pathlib.Path(f).parts
    if any(seg in ("tests", "benches", "examples", "fuzz") for seg in parts):
        continue
    text = (base / f).read_text()
    prod = without_test_items(text)
    clean = strip_comments_and_strings(prod)

    for m in SAT_RE.finditer(clean):
        line = clean.count("\n", 0, m.start()) + 1
        failures.append(f"{f}:{line} [saturation]: {m.group(0)}")

    for m in CHECKED_RE.finditer(clean):
        depth = 1
        pos = m.end()
        n = len(clean)
        while pos < n and depth > 0:
            if clean[pos] == "(":
                depth += 1
            elif clean[pos] == ")":
                depth -= 1
            pos += 1
        if depth == 0:
            u = UNWRAP_RE.match(clean, pos)
            if u:
                line = clean.count("\n", 0, m.start()) + 1
                snippet = " ".join(prod[m.start() : u.end()].split())
                failures.append(f"{f}:{line} [unwrapped-checked]: {snippet}")

if failures:
    for item in failures:
        print(f"FAIL {item}", file=sys.stderr)
    print(
        "FAIL: use checked_* with explicit fallback or ? propagation (RCA-ENF-5).",
        file=sys.stderr,
    )
    sys.exit(1)

print("OK: no saturating, wrapping, overflowing, or unwrapped checked_* calls in production code.")
PY
