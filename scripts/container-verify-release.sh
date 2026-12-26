#!/usr/bin/env bash
# Generate SBOM, scan OS + static Rust dependencies, enforce exception policy,
# produce SLSA/in-toto provenance, sign with an independent Ed25519 SSH key,
# verify release bundles offline, and optionally publish to a replaceable OCI
# registry such as zot (spec/containerization-with-podman/).
#
# Modes:
#   scripts/container-verify-release.sh [--bundle-dir DIR] [--ephemeral-key | --signing-key PATH] [--skip-db-update]
#   scripts/container-verify-release.sh --verify-only --bundle-dir DIR --trusted-pubkey PATH --signer-identity ID
#   scripts/container-verify-release.sh --publish-registry HOST:PORT/REPO [--bundle-dir DIR]
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"

MODE="release"
BUNDLE_DIR="$ROOT/target/containers"
SIGNING_KEY="${CONTAINER_SIGNING_KEY:-}"
SIGNER_ID="${CONTAINER_SIGNER_IDENTITY:-release@fhir-rust.local}"
TRUSTED_PUBKEY=""
EPHEMERAL_KEY=0
SKIP_DB_UPDATE=0
PUBLISH_REGISTRY=""
SIGN_NAMESPACE="fhir-rust-container-v1"

while [ $# -gt 0 ]; do
  case "$1" in
    --verify-only) MODE="verify" ;;
    --publish-registry) shift; MODE="publish"; PUBLISH_REGISTRY="$1" ;;
    --bundle-dir) shift; BUNDLE_DIR="$1" ;;
    --signing-key) shift; SIGNING_KEY="$1" ;;
    --signer-identity) shift; SIGNER_ID="$1" ;;
    --trusted-pubkey) shift; TRUSTED_PUBKEY="$1" ;;
    --ephemeral-key) EPHEMERAL_KEY=1 ;;
    --skip-db-update) SKIP_DB_UPDATE=1 ;;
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

ARCHIVE="$BUNDLE_DIR/fhir-axum-oci.tar"
DIGEST_FILE="$BUNDLE_DIR/image-digest.txt"
SBOM="$BUNDLE_DIR/fhir-axum.cdx.json"
PROVENANCE="$BUNDLE_DIR/provenance.json"
SUMS="$BUNDLE_DIR/SHA256SUMS"
SIG="$BUNDLE_DIR/SHA256SUMS.sig"

sha256_file_list() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    shasum -a 256 "$@"
  fi
}

sha256_check() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$1"
  else
    shasum -a 256 -c "$1"
  fi
}

verify_bundle() {
  [ -f "$TRUSTED_PUBKEY" ] || { echo "error: --trusted-pubkey file not found: $TRUSTED_PUBKEY" >&2; exit 1; }
  for f in "$ARCHIVE" "$DIGEST_FILE" "$SBOM" "$PROVENANCE" "$SUMS" "$SIG"; do
    [ -f "$f" ] || { echo "error: missing release bundle file: $f" >&2; exit 1; }
  done
  WORK="$(mktemp -d)"
  trap 'rm -rf "$WORK"' RETURN

  printf '%s namespaces="%s" %s\n' "$SIGNER_ID" "$SIGN_NAMESPACE" "$(cat "$TRUSTED_PUBKEY")" > "$WORK/allowed_signers"
  ssh-keygen -Y verify \
    -f "$WORK/allowed_signers" \
    -I "$SIGNER_ID" \
    -n "$SIGN_NAMESPACE" \
    -s "$SIG" < "$SUMS"

  (cd "$BUNDLE_DIR" && sha256_check SHA256SUMS)

  python3 - "$PROVENANCE" "$DIGEST_FILE" "$ARCHIVE" <<'PY'
import hashlib, json, sys
prov = json.load(open(sys.argv[1], encoding="utf-8"))
want_digest = open(sys.argv[2], encoding="utf-8").read().strip()
archive_sha = hashlib.sha256(open(sys.argv[3], "rb").read()).hexdigest()
subjects = prov.get("subject", [])
digests = {s.get("name"): s.get("digest", {}) for s in subjects}
if digests.get("fhir-axum-oci.tar", {}).get("sha256") != archive_sha:
    sys.exit("FAIL: provenance archive sha256 mismatch")
if digests.get("fhir-axum-image", {}).get("sha256") != want_digest.removeprefix("sha256:"):
    sys.exit("FAIL: provenance image digest mismatch")
print("OK: provenance subjects match archive and OCI image digest.")
PY
  echo "OK: release bundle signature, checksums, and provenance verified against $TRUSTED_PUBKEY"
}

if [ "$MODE" = "verify" ]; then
  verify_bundle
  exit 0
fi

if [ "$MODE" = "publish" ]; then
  [ -n "$PUBLISH_REGISTRY" ] || { echo "error: --publish-registry requires HOST:PORT/REPO" >&2; exit 64; }
  [ -f "$ARCHIVE" ] || { echo "error: missing $ARCHIVE" >&2; exit 1; }
  [ -f "$DIGEST_FILE" ] || { echo "error: missing $DIGEST_FILE" >&2; exit 1; }
  DIGEST="$(tr -d '[:space:]' < "$DIGEST_FILE")"
  SHORT_DIGEST="${DIGEST#sha256:}"
  SHORT_DIGEST="${SHORT_DIGEST:0:12}"
  LOCAL_TAG="localhost/fhir-rust/fhir-axum:publish-${SHORT_DIGEST}"
  REMOTE_TAG="${PUBLISH_REGISTRY}:sha256-${SHORT_DIGEST}"
  podman load -i "$ARCHIVE" | tee "$BUNDLE_DIR/load.log"
  LOADED_REF="$(awk '/Loaded image/{print $NF}' "$BUNDLE_DIR/load.log" | tail -1)"
  podman tag "$LOADED_REF" "$LOCAL_TAG"
  TLS_VERIFY=""
  case "$PUBLISH_REGISTRY" in
    127.0.0.1:*|localhost:*) TLS_VERIFY="--tls-verify=false" ;;
  esac
  # shellcheck disable=SC2086
  podman push $TLS_VERIFY "$LOCAL_TAG" "$REMOTE_TAG"
  echo "published: $REMOTE_TAG"
  podman rmi "$LOCAL_TAG" >/dev/null 2>&1 || true
  exit 0
fi

# ------------------------------------------------------------------ Release mode
mkdir -p "$BUNDLE_DIR"
[ -f "$ARCHIVE" ] || { echo "error: $ARCHIVE not found; run scripts/container-build.sh first" >&2; exit 1; }
[ -f "$DIGEST_FILE" ] || { echo "error: $DIGEST_FILE not found; run scripts/container-build.sh first" >&2; exit 1; }

echo "1/5 generating CycloneDX SBOM from fhir-axum/Cargo.lock..."
if command -v cargo-cyclonedx >/dev/null 2>&1; then
  cargo cyclonedx --manifest-path "$ROOT/fhir-axum/Cargo.toml" --format json --override-filename fhir-axum-sbom >/dev/null
  cp "$ROOT/fhir-axum/fhir-axum-sbom.json" "$SBOM"
  rm -f "$ROOT/fhir-axum/fhir-axum-sbom.json"
else
  # Deterministic lockfile-to-CycloneDX-1.5 conversion with zero network access.
  python3 - "$ROOT/fhir-axum/Cargo.lock" "$SBOM" <<'PY'
import datetime, json, sys, tomllib, uuid

lock_path, out_path = sys.argv[1], sys.argv[2]
with open(lock_path, "rb") as f:
    lock = tomllib.load(f)

components = []
for pkg in lock.get("package", []):
    name = pkg["name"]
    ver = pkg["version"]
    source = pkg.get("source", "")
    comp = {
        "type": "library",
        "bom-ref": f"pkg:cargo/{name}@{ver}",
        "name": name,
        "version": ver,
        "purl": f"pkg:cargo/{name}@{ver}",
    }
    if "checksum" in pkg:
        comp["hashes"] = [{"alg": "SHA-256", "content": pkg["checksum"]}]
    if source:
        comp["properties"] = [{"name": "cargo:source", "value": source}]
    components.append(comp)

if len(components) < 100:
    sys.exit(f"FAIL: expected >= 100 locked Rust components in SBOM, got {len(components)}")

bom = {
    "bomFormat": "CycloneDX",
    "specVersion": "1.5",
    "serialNumber": f"urn:uuid:{uuid.uuid4()}",
    "version": 1,
    "metadata": {
        "timestamp": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "tools": [{"vendor": "fhir-rust", "name": "container-verify-release.sh", "version": "1.0"}],
        "component": {
            "type": "application",
            "name": "fhir-axum",
            "purl": "pkg:cargo/fhir-axum",
        },
    },
    "components": components,
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(bom, f, indent=2)
    f.write("\n")
print(f"generated CycloneDX 1.5 SBOM with {len(components)} locked Rust components")
PY
fi

SBOM_COUNT="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1])).get("components",[])))' "$SBOM")"
[ "$SBOM_COUNT" -ge 100 ] || { echo "FAIL: SBOM coverage too small ($SBOM_COUNT components)" >&2; exit 1; }
echo "SBOM component count: $SBOM_COUNT"

echo "2/5 scanning OS archive and static Rust dependencies..."
if command -v cargo-deny >/dev/null 2>&1; then
  (cd "$ROOT/fhir-axum" && cargo deny --all-features check advisories licenses bans sources)
else
  echo "note: cargo-deny not installed locally; relying on Trivy SBOM scan + CI fhir-security.yml"
fi

if ! command -v trivy >/dev/null 2>&1; then
  echo "error: trivy is required for container vulnerability scanning" >&2
  exit 1
fi

TRIVY_COMMON_FLAGS=(
  --quiet
  --format json
  --severity "HIGH,CRITICAL"
  --db-repository ghcr.io/aquasecurity/trivy-db:2
  --java-db-repository ghcr.io/aquasecurity/trivy-java-db:1
)
TRIVY_IMG_FLAGS=("${TRIVY_COMMON_FLAGS[@]}")
TRIVY_SBOM_FLAGS=("${TRIVY_COMMON_FLAGS[@]}")
if [ "$SKIP_DB_UPDATE" -eq 1 ]; then
  TRIVY_IMG_FLAGS+=(--skip-db-update --skip-check-update --skip-version-check)
  TRIVY_SBOM_FLAGS+=(--skip-db-update --skip-version-check)
fi

OCI_DIR="$(mktemp -d)"
trap 'rm -rf "$OCI_DIR"' EXIT
tar -xf "$ARCHIVE" -C "$OCI_DIR"
trivy image "${TRIVY_IMG_FLAGS[@]}" --input "$OCI_DIR" --output "$BUNDLE_DIR/trivy-image.json"
trivy sbom "${TRIVY_SBOM_FLAGS[@]}" --output "$BUNDLE_DIR/trivy-sbom.json" "$SBOM"
rm -rf "$OCI_DIR"

# Assert scanner coverage and enforce release blocking / exception policy.
python3 - "$BUNDLE_DIR/trivy-image.json" "$BUNDLE_DIR/trivy-sbom.json" "$ROOT/containers/exceptions.toml" "$SBOM_COUNT" <<'PY'
import datetime, json, sys, tomllib

img_report = json.load(open(sys.argv[1], encoding="utf-8"))
sbom_report = json.load(open(sys.argv[2], encoding="utf-8"))
exc_doc = tomllib.load(open(sys.argv[3], "rb"))
expected_sbom = int(sys.argv[4])

sbom_results = sbom_report.get("Results") or []
if not sbom_results:
    sys.exit("FAIL: Trivy SBOM scan produced zero Result targets (coverage check failed)")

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
for label, report in (("image", img_report), ("sbom", sbom_report)):
    for res in report.get("Results") or []:
        for v in res.get("Vulnerabilities") or []:
            vid = v.get("VulnerabilityID", "")
            pkg = v.get("PkgName", "")
            sev = v.get("Severity", "")
            fixed = v.get("FixedVersion", "")
            cisa_kev = bool(v.get("CVSS", {})) and "KEV" in str(v.get("DataSource", ""))
            if sev not in ("HIGH", "CRITICAL"):
                continue
            if fixed or cisa_kev:
                blocked.append(f"[{label}] FIXABLE/KEV {sev} {vid} in {pkg} (fixed in {fixed or 'KEV'})")
            elif (vid, pkg) in exceptions:
                exempted.append(f"[{label}] EXEMPTED {sev} {vid} in {pkg} (owner: {exceptions[(vid, pkg)]['owner']}, expires: {exceptions[(vid, pkg)]['expires']})")
            else:
                blocked.append(f"[{label}] UNEXEMPTED {sev} {vid} in {pkg} (no fix; add reviewed entry to containers/exceptions.toml if accepted)")

for line in exempted:
    print(line)
if blocked:
    for line in blocked:
        print("BLOCK:", line, file=sys.stderr)
    sys.exit(1)
print(f"OK: Trivy image + SBOM scans passed ({expected_sbom} Rust crates in SBOM, 0 blocking findings, {len(exempted)} exempted).")
PY

echo "3/5 generating SLSA v1.0 / in-toto provenance..."
IMAGE_DIGEST="$(tr -d '[:space:]' < "$DIGEST_FILE")"
GIT_COMMIT="$(GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -C "$ROOT" rev-parse HEAD)"
python3 - "$PROVENANCE" "$ARCHIVE" "$IMAGE_DIGEST" "$SBOM" "$ROOT/Containerfile" "$ROOT/containers/images.lock" "$GIT_COMMIT" <<'PY'
import datetime, hashlib, json, sys

out_path, archive_path, image_digest, sbom_path, cf_path, lock_path, commit = sys.argv[1:8]

def sha256_file(p):
    return hashlib.sha256(open(p, "rb").read()).hexdigest()

now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
provenance = {
    "_type": "https://in-toto.io/Statement/v1",
    "subject": [
        {
            "name": "fhir-axum-image",
            "digest": {"sha256": image_digest.removeprefix("sha256:")},
        },
        {
            "name": "fhir-axum-oci.tar",
            "digest": {"sha256": sha256_file(archive_path)},
        },
        {
            "name": "fhir-axum.cdx.json",
            "digest": {"sha256": sha256_file(sbom_path)},
        },
    ],
    "predicateType": "https://slsa.dev/provenance/v1",
    "predicate": {
        "buildDefinition": {
            "buildType": "https://fhir-rust.github.io/buildtypes/podman-containerfile/v1",
            "externalParameters": {
                "source": "https://github.com/fhir-rust/fhir-rust",
                "commit": commit,
                "containerfile": "Containerfile",
            },
            "resolvedDependencies": [
                {"uri": "file://Containerfile", "digest": {"sha256": sha256_file(cf_path)}},
                {"uri": "file://containers/images.lock", "digest": {"sha256": sha256_file(lock_path)}},
            ],
        },
        "runDetails": {
            "builder": {"id": "rootless-podman"},
            "metadata": {"finishedOn": now},
        },
    },
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(provenance, f, indent=2)
    f.write("\n")
PY

echo "4/5 computing SHA256SUMS..."
(cd "$BUNDLE_DIR" && sha256_file_list fhir-axum-oci.tar image-digest.txt fhir-axum.cdx.json provenance.json > SHA256SUMS)

echo "5/5 signing SHA256SUMS with independent Ed25519 SSH key..."
if [ "$EPHEMERAL_KEY" -eq 1 ]; then
  rm -f "$BUNDLE_DIR/ephemeral" "$BUNDLE_DIR/ephemeral.pub"
  ssh-keygen -q -t ed25519 -N "" -C "$SIGNER_ID" -f "$BUNDLE_DIR/ephemeral"
  SIGNING_KEY="$BUNDLE_DIR/ephemeral"
  TRUSTED_PUBKEY="$BUNDLE_DIR/ephemeral.pub"
fi

if [ -z "$SIGNING_KEY" ]; then
  echo "error: provide --signing-key PATH (or CONTAINER_SIGNING_KEY) or --ephemeral-key for test runs" >&2
  exit 1
fi
[ -f "$SIGNING_KEY" ] || { echo "error: signing key not found: $SIGNING_KEY" >&2; exit 1; }

rm -f "$SIG"
ssh-keygen -Y sign -f "$SIGNING_KEY" -n "$SIGN_NAMESPACE" "$SUMS"

if [ -n "${COSIGN_KEY:-}" ] && command -v cosign >/dev/null 2>&1; then
  cosign sign-blob --yes --key "$COSIGN_KEY" --tlog-upload=false --output-signature "$SUMS.cosign.sig" "$SUMS"
fi

if [ -z "$TRUSTED_PUBKEY" ] && [ -f "${SIGNING_KEY}.pub" ]; then
  TRUSTED_PUBKEY="${SIGNING_KEY}.pub"
fi

if [ -n "$TRUSTED_PUBKEY" ]; then
  verify_bundle
fi

echo "OK: release bundle ready in $BUNDLE_DIR"
