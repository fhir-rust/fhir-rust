#!/usr/bin/env bash
# Resolve and check/update OCI image manifest-list SHA-256 digests tracked in
# containers/images.lock, keeping Containerfile, scripts/db.sh, GitHub Actions
# workflows, Woodpecker pipelines, and container docs synchronized.
#
# Uses OCI Distribution Spec v2 HTTP APIs directly via Python 3 stdlib — no
# Docker daemon, Google tooling, or registry credentials required for public
# images.
#
# Usage:
#   scripts/update-container-digests.sh --check [--write-patch FILE]
#   scripts/update-container-digests.sh --update
#   scripts/update-container-digests.sh --resolve REGISTRY/REPO:TAG
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"

MODE=""
PATCH_FILE=""
RESOLVE_REF=""

while [ $# -gt 0 ]; do
  case "$1" in
    --check) MODE="check" ;;
    --update) MODE="update" ;;
    --write-patch)
      shift
      [ $# -gt 0 ] || { echo "error: --write-patch requires a path" >&2; exit 64; }
      PATCH_FILE="$1"
      ;;
    --resolve)
      shift
      [ $# -gt 0 ] || { echo "error: --resolve requires a registry/repo:tag reference" >&2; exit 64; }
      MODE="resolve"
      RESOLVE_REF="$1"
      ;;
    -h|--help)
      sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "error: unknown option '$1'" >&2
      exit 64
      ;;
  esac
  shift
done

[ -n "$MODE" ] || MODE="check"

exec python3 - "$ROOT" "$MODE" "$PATCH_FILE" "$RESOLVE_REF" <<'PY'
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

root = pathlib.Path(sys.argv[1])
mode = sys.argv[2]
patch_file = sys.argv[3]
resolve_ref = sys.argv[4]

ACCEPT = ", ".join([
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
])


def split_ref(ref: str):
    if "@" in ref:
        ref = ref.split("@", 1)[0]
    first, rest = ref.split("/", 1)
    if ":" not in rest:
        raise ValueError(f"missing tag in {ref!r}")
    repo, tag = rest.rsplit(":", 1)
    return first, repo, tag


def api_host(registry: str) -> str:
    if registry in ("docker.io", "index.docker.io"):
        return "registry-1.docker.io"
    return registry


def parse_www_authenticate(header: str):
    if not header.lower().startswith("bearer "):
        return None
    params = {}
    for m in re.finditer(r'([a-zA-Z0-9_-]+)="([^"]*)"', header[7:]):
        params[m.group(1)] = m.group(2)
    return params


def http_get(url: str, headers: dict):
    req = urllib.request.Request(url, headers=headers, method="GET")
    with urllib.request.urlopen(req, timeout=30) as resp:
        return resp.read(), dict(resp.headers.items())


def resolve_digest(registry: str, repo: str, tag: str):
    host = api_host(registry)
    manifest_url = f"https://{host}/v2/{repo}/manifests/{tag}"
    headers = {"Accept": ACCEPT, "User-Agent": "fhir-rust-digest-updater/1.0"}
    raw = None
    resp_headers = {}
    try:
        raw, resp_headers = http_get(manifest_url, headers)
    except urllib.error.HTTPError as e:
        if e.code != 401:
            raise RuntimeError(f"HTTP {e.code} fetching {manifest_url}") from e
        auth_header = e.headers.get("WWW-Authenticate", "")
        params = parse_www_authenticate(auth_header)
        if not params or "realm" not in params:
            raise RuntimeError(f"unsupported WWW-Authenticate for {manifest_url}: {auth_header}")
        realm = params.pop("realm")
        token_url = realm + ("&" if "?" in realm else "?") + urllib.parse.urlencode(params)
        token_raw, _ = http_get(token_url, {"User-Agent": "fhir-rust-digest-updater/1.0"})
        token_data = json.loads(token_raw.decode("utf-8"))
        token = token_data.get("token") or token_data.get("access_token")
        if not token:
            raise RuntimeError(f"no token returned from {realm}")
        headers["Authorization"] = f"Bearer {token}"
        raw, resp_headers = http_get(manifest_url, headers)

    computed = "sha256:" + hashlib.sha256(raw).hexdigest()
    header_digest = None
    for k, v in resp_headers.items():
        if k.lower() == "docker-content-digest":
            header_digest = v.strip()
            break
    if header_digest and header_digest.startswith("sha256:") and header_digest != computed:
        raise RuntimeError(
            f"digest mismatch for {registry}/{repo}:{tag}: "
            f"Docker-Content-Digest={header_digest}, computed={computed}"
        )

    doc = json.loads(raw.decode("utf-8"))
    media_type = doc.get("mediaType", "")
    arches = []
    if "manifests" in doc:
        for m in doc["manifests"]:
            p = m.get("platform", {})
            os_name = p.get("os", "")
            arch = p.get("architecture", "")
            if os_name == "linux" and arch in ("amd64", "arm64"):
                if arch not in arches:
                    arches.append(arch)
    else:
        arches = ["single"]
    return header_digest or computed, media_type, sorted(arches)


def parse_lock(path: pathlib.Path):
    rows = []
    for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        parts = [p.strip() for p in stripped.split("|")]
        if len(parts) != 7:
            raise ValueError(f"{path}:{lineno}: expected 7 pipe-separated fields, got {len(parts)}")
        rows.append({
            "key": parts[0],
            "registry_repo": parts[1],
            "tag": parts[2],
            "digest": parts[3],
            "human_version": parts[4],
            "role": parts[5],
            "independence_status": parts[6],
        })
    return rows


def sync_targets(root: pathlib.Path):
    targets = []
    for rel in ["Containerfile", "containers/oracle/Containerfile"]:
        p = root / rel
        if p.is_file():
            targets.append(p)
    for pattern in [
        "fhir-*/scripts/db.sh",
        "fhir-*/scripts/*/Containerfile",
        "fhir-*/doc/containers.md",
        "fhir-*/.woodpecker/*.yaml",
        ".github/workflows/*.yml",
        ".github/workflows/*.yaml",
    ]:
        targets.extend(sorted(root.glob(pattern)))
    return targets


if mode == "resolve":
    reg, repo, tag = split_ref(resolve_ref)
    digest, media_type, arches = resolve_digest(reg, repo, tag)
    print(f"{reg}/{repo}:{tag}@{digest}  mediaType={media_type}  arches={','.join(arches)}")
    sys.exit(0)

lock_path = root / "containers" / "images.lock"
if not lock_path.is_file():
    print(f"error: {lock_path} not found", file=sys.stderr)
    sys.exit(1)

rows = parse_lock(lock_path)
updates = []
errors = 0

for row in rows:
    reg, repo = row["registry_repo"].split("/", 1)
    tag = row["tag"]
    old_digest = row["digest"]
    try:
        new_digest, _mt, arches = resolve_digest(reg, repo, tag)
    except Exception as exc:
        print(f"ERROR {row['key']} ({row['registry_repo']}:{tag}): {exc}", file=sys.stderr)
        errors += 1
        continue
    arch_str = ",".join(arches)
    if new_digest != old_digest:
        print(f"UPDATE {row['key']}: {row['registry_repo']}:{tag} [{arch_str}]")
        print(f"  old: {old_digest}")
        print(f"  new: {new_digest}")
        updates.append((row, old_digest, new_digest))
    else:
        print(f"OK     {row['key']}: {row['registry_repo']}:{tag}@{old_digest} [{arch_str}]")

if errors:
    sys.exit(2)

if not updates:
    print("All pinned container digests match upstream.")
    sys.exit(0)

if mode == "check":
    if patch_file:
        # Generate a non-mutating patch proposal using a temporary rewrite.
        diff_chunks = []
        all_files = [lock_path] + sync_targets(root)
        for path in all_files:
            orig = path.read_text(encoding="utf-8")
            updated = orig
            for row, old_digest, new_digest in updates:
                old_ref = f"{row['registry_repo']}:{row['tag']}@{old_digest}"
                new_ref = f"{row['registry_repo']}:{row['tag']}@{new_digest}"
                updated = updated.replace(old_ref, new_ref)
                if path == lock_path:
                    updated = updated.replace(f"| {old_digest} |", f"| {new_digest} |")
            if updated != orig:
                import difflib
                rel = path.relative_to(root).as_posix()
                diff_chunks.extend(difflib.unified_diff(
                    orig.splitlines(keepends=True),
                    updated.splitlines(keepends=True),
                    fromfile=f"a/{rel}",
                    tofile=f"b/{rel}",
                ))
        out_path = pathlib.Path(patch_file)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text("".join(diff_chunks), encoding="utf-8")
        print(f"Wrote digest update proposal patch to {out_path}")
    sys.exit(1)

# mode == "update"
lock_text = lock_path.read_text(encoding="utf-8")
for row, old_digest, new_digest in updates:
    lock_text = lock_text.replace(f"| {old_digest} |", f"| {new_digest} |")
lock_path.write_text(lock_text, encoding="utf-8")

changed_files = [lock_path]
for path in sync_targets(root):
    orig = path.read_text(encoding="utf-8")
    updated = orig
    for row, old_digest, new_digest in updates:
        old_ref = f"{row['registry_repo']}:{row['tag']}@{old_digest}"
        new_ref = f"{row['registry_repo']}:{row['tag']}@{new_digest}"
        updated = updated.replace(old_ref, new_ref)
    if updated != orig:
        path.write_text(updated, encoding="utf-8")
        changed_files.append(path)

print(f"Updated {len(updates)} digest(s) across {len(changed_files)} file(s).")
PY
