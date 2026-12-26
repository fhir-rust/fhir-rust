#!/usr/bin/env bash
# Verify the minimal Debian shared base image built by build-debian-base.sh.
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"

BASE_ARCHIVE="${BASE_ARCHIVE:-$ROOT/target/containers/debian-base-oci.tar}"
MANIFEST="${MANIFEST:-$ROOT/target/containers/debian-base-manifest.txt}"

[ -f "$BASE_ARCHIVE" ] || { echo "error: $BASE_ARCHIVE not found" >&2; exit 1; }
[ -f "$MANIFEST" ] || { echo "error: $MANIFEST not found" >&2; exit 1; }

# Verify expected packages exist in the recorded manifest.
for pkg in base-files ca-certificates libc6 tzdata; do
  grep -qE "^${pkg}\t" "$MANIFEST" || { echo "FAIL: missing $pkg in $MANIFEST" >&2; exit 1; }
done

# Inspect archive config and layers without executing a shell inside the base.
python3 - "$BASE_ARCHIVE" <<'PY'
import json, sys, tarfile

archive = sys.argv[1]
with tarfile.open(archive, "r") as tf:
    index = json.load(tf.extractfile("index.json"))
    m_digest = index["manifests"][0]["digest"].split(":", 1)[1]
    manifest = json.load(tf.extractfile(f"blobs/sha256/{m_digest}"))
    c_digest = manifest["config"]["digest"].split(":", 1)[1]
    config = json.load(tf.extractfile(f"blobs/sha256/{c_digest}"))
    user = config.get("config", {}).get("User", "")
    if user != "65532:65532":
        sys.exit(f"FAIL: expected User 65532:65532, got {user!r}")
    layer_digest = manifest["layers"][0]["digest"].split(":", 1)[1]
    with tarfile.open(fileobj=tf.extractfile(f"blobs/sha256/{layer_digest}"), mode="r:*") as lf:
        names = set(lf.getnames())
    for required in ("etc/ssl/certs/ca-certificates.crt", "etc/passwd", "etc/group", "etc/nsswitch.conf", "usr/share/doc/base-manifest.txt"):
        if required not in names and f"./{required}" not in names:
            sys.exit(f"FAIL: missing {required} in base image layer")
    for forbidden in ("usr/bin/apt", "usr/bin/apt-get", "usr/bin/curl", "usr/bin/gcc"):
        if forbidden in names or f"./{forbidden}" in names:
            sys.exit(f"FAIL: unexpected build/package tool {forbidden} in base image")
print("OK: debian shared base image config and filesystem verified (user 65532:65532, no apt/curl/gcc).")
PY

if command -v trivy >/dev/null 2>&1; then
  trivy image --input "$BASE_ARCHIVE" --severity HIGH,CRITICAL --exit-code 0 --format table
else
  echo "SKIP: trivy not installed; base image vulnerability scan deferred to CI."
fi
