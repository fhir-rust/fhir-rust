#!/usr/bin/env bash
# Is every secret that a workflow reads in MAINTAINERS.md's table of publishing
# identities? That table is what one works from to revoke a credential, and it
# said GitHub stored none while a workflow published with one (audit
# 2026-12-31, finding 18).
#
#   scripts/check-secrets-listed.sh [root]
#
# Exits non-zero, naming each secret that the table leaves out.
set -euo pipefail
cd "${1:-$(dirname "$0")/..}"

python3 - <<'PY'
import pathlib, re, sys

SECTION = "## Publishing identities and where they live"

workflows = pathlib.Path(".github/workflows")
used = {}
for path in sorted([*workflows.glob("*.yml"), *workflows.glob("*.yaml")]):
    text = path.read_text(encoding="utf-8")
    if re.search(r"^\s*secrets:\s*inherit\b|\bsecrets\[", text, re.M):
        sys.exit(f"{path}: reads secrets without naming them, so they cannot be listed")
    for name in re.findall(r"\bsecrets\.([A-Za-z_][A-Za-z0-9_]*)", text):
        used.setdefault(name, path)

_, found, section = pathlib.Path("MAINTAINERS.md").read_text(encoding="utf-8").partition(SECTION)
if not found:
    sys.exit(f"MAINTAINERS.md has no section '{SECTION}': the check is broken")
rows = "\n".join(l for l in section.split("\n## ")[0].splitlines() if l.startswith("|"))

if not used:
    sys.exit("no workflow reads a secret: the check is broken, or remove it")
missing = [name for name in sorted(used) if f"`{name}`" not in rows]
for name in missing:
    print(f"{name} (read by {used[name]}) is not in the table in MAINTAINERS.md")
if missing:
    sys.exit(1)
print(f"OK: MAINTAINERS.md lists all {len(used)} secrets that the workflows read.")
PY
