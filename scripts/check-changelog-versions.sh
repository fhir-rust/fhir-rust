#!/usr/bin/env bash
# Does every crate's version have a heading in its changelog? Ports 0.9.0 and
# fhir-axum 0.8.0, both breaking, were published with none (audit 2026-12-31,
# finding 7).
#
# A port's three crates, fhir-axum and fhir-store each need "## <version>" in
# their own CHANGELOG.md. The crates under fhir/ share fhir/CHANGELOG.md, whose
# headings name them: "## 6.0.0 (fhir) / 4.4.0 (fhir-r2, r3)". A heading may say
# "unreleased". Crates with `publish = false` are not checked. Only the version
# in the tree is checked, so run this before that version moves on.
#
#   scripts/check-changelog-versions.sh [root]
#
# Exits non-zero, listing each crate whose version has no heading.
set -euo pipefail
cd "${1:-$(dirname "$0")/..}"

python3 - <<'PY'
import pathlib, re, sys, tomllib

def toml(path):
    with path.open("rb") as h:
        return tomllib.load(h)

def fhir_headings(text):
    """(crate, version) pairs that the headings of fhir/CHANGELOG.md name."""
    pairs = set()
    for line in re.findall(r"^## +(.*)$", text, re.M):
        line = re.split(r"\s+[—-]\s+(?=\d{4}-|unreleased)", line, flags=re.I)[0]
        for part in line.split(" / "):
            m = re.fullmatch(r"\[?([0-9][^\s\]]*)\]?(?: \(([^)]*)\))?", part.strip())
            if not m:
                continue
            for name in (m[2] or "fhir").split(","):
                name = name.strip()
                if re.fullmatch(r"r\d+b?", name):
                    name = "fhir-" + name
                pairs.add((name, m[1]))
    return pairs

root = pathlib.Path(".")
manifests = sorted(
    m
    for pattern in ("fhir*/Cargo.toml", "fhir-*/crates/*/Cargo.toml", "fhir/*/Cargo.toml")
    for m in root.glob(pattern)
)
bad, checked = [], 0
for manifest in manifests:
    package = toml(manifest).get("package")
    if not package or package.get("publish") is False:
        continue
    family = manifest.parts[0]
    version = package["version"]
    if isinstance(version, dict):
        version = toml(root / family / "Cargo.toml")["workspace"]["package"]["version"]
    changelog = root / family / "CHANGELOG.md"
    text = changelog.read_text(encoding="utf-8") if changelog.exists() else ""
    name = package["name"]
    if family == "fhir":
        found = (name, version) in fhir_headings(text)
    else:
        found = re.search(rf"^## +\[?{re.escape(version)}\]?(?=\s|$)", text, re.M)
    checked += 1
    if not found:
        bad.append(f"{name} {version}: no heading in {changelog}")
if not checked:
    sys.exit("no crate found: the check is broken")
for line in bad:
    print(line)
if bad:
    sys.exit(f"{len(bad)} of {checked} crate versions have no changelog heading.")
print(f"OK: {checked} crate versions have a changelog heading.")
PY
