#!/usr/bin/env bash
# Verify the minimal Debian shared base image built by build-debian-base.sh.
#
# Options:
#   --skip-trivy       Skip Trivy vulnerability scan (for synthetic fixture tests)
#   --skip-db-update   Pass --skip-db-update to Trivy (for cached offline DB runs)
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"

SKIP_TRIVY=0
SKIP_DB_UPDATE=0
while [ $# -gt 0 ]; do
  case "$1" in
    --skip-trivy) SKIP_TRIVY=1 ;;
    --skip-db-update) SKIP_DB_UPDATE=1 ;;
    -h|--help)
      sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "error: unknown option '$1'" >&2
      exit 64
      ;;
  esac
  shift
done

BASE_ARCHIVE="${BASE_ARCHIVE:-$ROOT/target/containers/debian-base-oci.tar}"
MANIFEST="${MANIFEST:-$ROOT/target/containers/debian-base-manifest.txt}"

[ -f "$BASE_ARCHIVE" ] || { echo "error: $BASE_ARCHIVE not found" >&2; exit 1; }
[ -f "$MANIFEST" ] || { echo "error: $MANIFEST not found" >&2; exit 1; }

# Verify expected packages exist in the recorded manifest (POSIX blank class, not GNU-unsupported \t in ERE).
for pkg in base-files ca-certificates libaio1 libc6 tzdata; do
  grep -qE "^${pkg}[[:blank:]]" "$MANIFEST" || { echo "FAIL: missing $pkg in $MANIFEST" >&2; exit 1; }
done

# Inspect archive config and ALL layers without executing a shell inside the base.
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
    names = set()
    for layer in manifest.get("layers", []):
        layer_digest = layer["digest"].split(":", 1)[1]
        with tarfile.open(fileobj=tf.extractfile(f"blobs/sha256/{layer_digest}"), mode="r:*") as lf:
            names.update(lf.getnames())
    for required in ("etc/ssl/certs/ca-certificates.crt", "etc/passwd", "etc/group", "etc/nsswitch.conf", "usr/share/doc/base-manifest.txt"):
        if required not in names and f"./{required}" not in names:
            sys.exit(f"FAIL: missing {required} in base image layers")
    if not any(name.endswith("/libaio.so.1") for name in names):
        sys.exit("FAIL: missing libaio.so.1 in base image layers")
    for forbidden in ("usr/bin/apt", "usr/bin/apt-get", "usr/bin/curl", "usr/bin/gcc"):
        if forbidden in names or f"./{forbidden}" in names:
            sys.exit(f"FAIL: unexpected build/package tool {forbidden} in base image")
print("OK: debian shared base image config and filesystem verified (user 65532:65532, no apt/curl/gcc).")
PY

if [ "$SKIP_TRIVY" -eq 1 ]; then
  echo "SKIP: trivy scan skipped (--skip-trivy)."
elif command -v trivy >/dev/null 2>&1; then
  OCI_DIR="$(mktemp -d)"
  trap 'rm -rf "$OCI_DIR"' EXIT
  tar -xf "$BASE_ARCHIVE" -C "$OCI_DIR"
  TRIVY_FLAGS=(
    --quiet
    --format json
    --severity "HIGH,CRITICAL"
    --db-repository ghcr.io/aquasecurity/trivy-db:2
    --java-db-repository ghcr.io/aquasecurity/trivy-java-db:1
  )
  if [ "$SKIP_DB_UPDATE" -eq 1 ]; then
    TRIVY_FLAGS+=(--skip-db-update --skip-check-update --skip-version-check)
  fi
  trivy image "${TRIVY_FLAGS[@]}" --input "$OCI_DIR" --output "$OCI_DIR/trivy.json"
  python3 - "$OCI_DIR/trivy.json" "$ROOT/containers/exceptions.toml" <<'PY'
import datetime, json, sys, tomllib

report = json.load(open(sys.argv[1], encoding="utf-8"))
exc_doc = tomllib.load(open(sys.argv[2], "rb"))
results = report.get("Results") or []
if not results:
    sys.exit("FAIL: Trivy base image scan produced zero Result targets (coverage check failed)")

today = datetime.date.today()
exceptions = {}
for exc in exc_doc.get("exception", []):
    for field in ("id", "package", "reason", "owner", "mitigation", "expires"):
        if not exc.get(field):
            sys.exit(f"FAIL: exception missing required field '{field}': {exc}")
    exp = datetime.date.fromisoformat(str(exc["expires"]))
    if exp < today:
        sys.exit(f"FAIL: exception {exc['id']} expired on {exp}")
    exceptions[(exc["id"], exc["package"])] = exc

blocked = []
exempted = []
for res in results:
    for v in res.get("Vulnerabilities") or []:
        vid = v.get("VulnerabilityID", "")
        pkg = v.get("PkgName", "")
        sev = v.get("Severity", "")
        fixed = v.get("FixedVersion", "")
        cisa_kev = bool(v.get("CVSS", {})) and "KEV" in str(v.get("DataSource", ""))
        if sev not in ("HIGH", "CRITICAL"):
            continue
        if fixed or cisa_kev:
            blocked.append(f"FIXABLE/KEV {sev} {vid} in {pkg} (fixed in {fixed or 'KEV'})")
        elif (vid, pkg) in exceptions:
            exempted.append(f"EXEMPTED {sev} {vid} in {pkg} (owner: {exceptions[(vid, pkg)]['owner']}, expires: {exceptions[(vid, pkg)]['expires']})")
        else:
            blocked.append(f"UNEXEMPTED {sev} {vid} in {pkg} (no fix; add reviewed entry to containers/exceptions.toml if accepted)")

for line in exempted:
    print(line)
if blocked:
    for line in blocked:
        print("BLOCK:", line, file=sys.stderr)
    sys.exit(1)
print(f"OK: Trivy debian shared base scan passed (0 blocking findings, {len(exempted)} exempted).")
PY
else
  echo "SKIP: trivy not installed; base image vulnerability scan deferred to CI."
fi
