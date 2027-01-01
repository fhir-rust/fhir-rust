#!/usr/bin/env bash
# Does the apt source that INSTALL.md tells the reader to add exist, and does it
# hold each package the pages say to install? INSTALL.md named a flat
# repository that the server does not serve, and a package it does not have
# (audit 2026-12-31, finding 5).
#
# This reads the published repository, so it needs the network. Run it after a
# change to the install instructions and after publishing to the apt repository.
#
#   scripts/check-install-apt.sh [root]
#
# Exits non-zero if an index cannot be read or a package is not in it.
set -euo pipefail
cd "${1:-$(dirname "$0")/..}"

python3 - <<'PY'
import json, pathlib, re, sys, urllib.request

install = pathlib.Path("INSTALL.md").read_text(encoding="utf-8")
source = re.search(r"^Types: deb\n((?:[A-Za-z-]+: .*\n)+)", install, re.M)
if not source:
    sys.exit("INSTALL.md has no 'Types: deb' source block: the check is broken")
fields = dict(line.split(": ", 1) for line in source[1].splitlines())
base = fields["URIs"].rstrip("/")

# Packages named in a shell block of INSTALL.md, or in llms.json's apt line.
commands = "\n".join(re.findall(r"^```sh\n(.*?)^```", install, re.M | re.S))
llms = pathlib.Path("llms.json")
if llms.exists():
    commands += "\n" + json.loads(llms.read_text(encoding="utf-8"))["install"].get("apt", "")
wanted = set(re.findall(r"\bapt(?:-get)? install (?:--?[a-z-]+ )*([a-z0-9][a-z0-9+.-]*)", commands))
if not wanted:
    sys.exit("no documented 'apt install' found: the check is broken")

def read(url):
    request = urllib.request.Request(url, headers={"User-Agent": "install-check"})
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.read().decode()
    except OSError as error:
        sys.exit(f"cannot read {url}: {error}")

suite = fields["Suites"]
if suite.endswith("/"):
    indexes = [f"{base}/{suite.removeprefix('./')}Packages"]
else:
    indexes = [
        f"{base}/dists/{suite}/{component}/binary-{arch}/Packages"
        for component in fields["Components"].split()
        for arch in ("amd64", "arm64")
    ]
bad = 0
for url in indexes:
    held = set(re.findall(r"^Package: (\S+)$", read(url), re.M))
    for package in sorted(wanted - held):
        print(f"{package} is documented but not in {url}")
        bad += 1
if bad:
    sys.exit(1)
print(f"OK: {', '.join(sorted(wanted))} in {len(indexes)} published index(es).")
PY
