#!/usr/bin/env bash
# Does the version a page tells the reader to depend on select the crate in
# this tree? A README that says `fhir-mysql-store = "0.4.0"` installs a release
# without the security fixes since (F-223).
#
# Checked: dependency lines for this repository's crates in every tracked
# Markdown file, and in the `//!` crate documentation of every tracked Rust file,
# which is the front page on docs.rs. Not checked: changelogs and audits (history), `fhir/fhir.md` (a
# generated transcript), the website (synced copies), and the files in EXEMPT.
#
#   scripts/check-readme-versions.sh
#
# Exits non-zero, listing each line that selects another version.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - <<'PY'
import re, subprocess, sys, tomllib

def tracked(pattern):
    out = subprocess.run(["git", "ls-files", "-z", pattern], check=True, capture_output=True, text=True)
    return [f for f in out.stdout.split("\0") if f]

# Part of published versions, which cannot change (O10.11). Remove each with
# the next release of its crate.
EXEMPT = {
    "fhir/fhir-r2/README.md",
    "fhir/fhir-r3/README.md",
    "fhir/fhir-r4/README.md",
    "fhir/fhir-r4b/README.md",
    "fhir/fhir-r6/README.md",
}
SKIP = re.compile(r"CHANGELOG|audit|^fhir-rust\.github\.io/|^fhir/fhir\.md$")
LINE = re.compile(r'^\s*#?\s*(fhir[a-z0-9-]*)\s*=\s*(?:"([^"]+)"|\{.*?version\s*=\s*"([^"]+)")')

versions = {}
for f in tracked("*Cargo.toml"):
    with open(f, "rb") as h:
        t = tomllib.load(h)
    package = t.get("package", {})
    v = package.get("version")
    if isinstance(v, dict):
        with open(re.sub(r"crates/.*", "Cargo.toml", f), "rb") as h:
            v = tomllib.load(h)["workspace"]["package"]["version"]
    if v:
        versions[package["name"]] = [int(n) for n in v.split("-")[0].split(".")]

def selects(wanted, have):
    """Cargo's default (caret) rule."""
    want = [int(n) for n in wanted.lstrip("^").split(".")]
    fixed = next((i for i, n in enumerate(want) if n), len(want) - 1) + 1
    return want[:fixed] == have[:fixed] and want <= have

bad = checked = 0
for f in tracked("*.md") + tracked("*.rs"):
    if SKIP.search(f) or f in EXEMPT:
        continue
    with open(f, encoding="utf-8") as h:
        for number, line in enumerate(h, 1):
            if f.endswith(".rs"):
                # Only crate documentation: elsewhere the text is test data.
                if not line.startswith("//!"):
                    continue
                m = LINE.match(line[3:])
            else:
                m = LINE.match(line)
            if not m or m[1] not in versions:
                continue
            checked += 1
            have = versions[m[1]]
            if not selects(m[2] or m[3], have):
                bad += 1
                print(f"{f}:{number}: {line.strip()} does not select {m[1]} {'.'.join(map(str, have))}")
if not checked:
    sys.exit("no dependency line found: the check is broken")
if bad:
    sys.exit(f"{bad} of {checked} dependency lines select another version.")
print(f"OK: {checked} dependency lines select the version in this tree.")
PY
