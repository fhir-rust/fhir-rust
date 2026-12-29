#!/usr/bin/env bash
# Run the 4-step independence test suite from spec/containerization-with-podman/:
#   1. Block Docker and Google registries/CLIs; build & smoke-test with rootless Podman.
#   2. Cache pinned inputs (toolchain stage + cargo vendor); rebuild with --network=none.
#   3. Transfer OCI archive + verification material to an isolated directory, remove
#      the local image tag, verify signature/provenance/checksums against a separately
#      trusted public key, podman load, and smoke-test with zero registry pulls.
#   4. Write target/containers/independence-report.json recording passed, skipped,
#      and remaining flagged dependencies.
#
# Options:
#   --skip-db-update   Pass --skip-db-update to Trivy (for offline/cached DB runs)
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"

SKIP_DB_UPDATE=0
while [ $# -gt 0 ]; do
  case "$1" in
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

export CONTAINERS_REGISTRIES_CONF="$ROOT/containers/registries-independent.conf"

OUT_DIR="$ROOT/target/containers"
REPORT="$OUT_DIR/independence-report.json"
mkdir -p "$OUT_DIR"

WORK="$(mktemp -d)"
cleanup() {
  podman rmi localhost/fhir-rust/fhir-axum:indep localhost/fhir-rust-toolchain:cached >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

# Prepend blocking shims for docker and Google CLIs so any accidental call fails hard.
SHIM_BIN="$WORK/blocked-bin"
mkdir -p "$SHIM_BIN"
for cmd in docker gcloud gsutil; do
  cat > "$SHIM_BIN/$cmd" <<EOF
#!/usr/bin/env bash
echo "ERROR: '$cmd' is blocked by container independence test (spec/containerization-with-podman/)" >&2
exit 99
EOF
  chmod +x "$SHIM_BIN/$cmd"
done
export PATH="$SHIM_BIN:$PATH"

STATUS_BUILD="failed"
STATUS_OFFLINE="failed"
STATUS_VERIFY="failed"
STATUS_TRANSFER="failed"
OFFLINE_NOTE=""
SKIPPED=()

echo "=== Step 1: Independent rootless Podman build (Docker & Google blocked) ==="
"$ROOT/scripts/container-build.sh" \
  --tag localhost/fhir-rust/fhir-axum:indep \
  --archive "$OUT_DIR/fhir-axum-oci.tar"
"$ROOT/scripts/container-smoke-test.sh" --image localhost/fhir-rust/fhir-axum:indep --pull-fixtures
STATUS_BUILD="passed"

echo "=== Step 2: Cache pinned inputs & rebuild with --network=none ==="
if command -v cargo >/dev/null 2>&1; then
  "$ROOT/scripts/container-build.sh" \
    --target toolchain \
    --tag localhost/fhir-rust-toolchain:cached \
    --no-export
  VENDOR_CTX="$WORK/offline-ctx"
  mkdir -p "$VENDOR_CTX"
  # Copy allowlisted repo sources into isolated offline context + cargo vendor.
  python3 - "$ROOT" "$VENDOR_CTX" <<'PY'
import pathlib, shutil, sys
root, dst = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
for rel in ["LICENSE.md", "LICENSES", "rust-toolchain.toml", "fhir-store", "fhir-axum"]:
    s = root / rel
    if s.is_dir():
        shutil.copytree(s, dst / rel, ignore=shutil.ignore_patterns("target", ".git", "*.sqlite*", "spec-cache", "corpus"))
    elif s.is_file():
        shutil.copy2(s, dst / rel)
for port in ["sqlite", "postgresql", "mysql", "mariadb", "mssql", "oracle"]:
    p = root / f"fhir-{port}"
    shutil.copy2(p / "Cargo.toml", (dst / f"fhir-{port}" / "Cargo.toml").parent.mkdir(parents=True, exist_ok=True) or (dst / f"fhir-{port}" / "Cargo.toml"))
    shutil.copy2(p / "Cargo.lock", dst / f"fhir-{port}" / "Cargo.lock")
    for sub in ["map", "store", "gen"]:
        src_sub = p / "crates" / f"fhir-{port}-{sub}"
        dst_sub = dst / f"fhir-{port}" / "crates" / f"fhir-{port}-{sub}"
        dst_sub.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src_sub / "Cargo.toml", dst_sub / "Cargo.toml")
        shutil.copytree(src_sub / "src", dst_sub / "src")
        if (src_sub / "benches").is_dir():
            shutil.copytree(src_sub / "benches", dst_sub / "benches")
        if (src_sub / "assets").is_dir():
            shutil.copytree(src_sub / "assets", dst_sub / "assets")
fhir_src = root / "fhir"
fhir_dst = dst / "fhir"
fhir_dst.mkdir(parents=True, exist_ok=True)
for f in ["Cargo.toml", "Cargo.lock"]:
    shutil.copy2(fhir_src / f, fhir_dst / f)
shutil.copytree(fhir_src / "src", fhir_dst / "src")
if (fhir_src / "examples").is_dir():
    shutil.copytree(fhir_src / "examples", fhir_dst / "examples")
for member in fhir_src.iterdir():
    if member.is_dir() and member.name != "fuzz" and (member / "Cargo.toml").is_file():
        md = fhir_dst / member.name
        md.mkdir(parents=True, exist_ok=True)
        shutil.copy2(member / "Cargo.toml", md / "Cargo.toml")
        if (member / "src").is_dir():
            shutil.copytree(member / "src", md / "src")
        if (member / "examples").is_dir():
            shutil.copytree(member / "examples", md / "examples")
PY
  cargo vendor --manifest-path "$VENDOR_CTX/fhir-axum/Cargo.toml" --locked "$VENDOR_CTX/.cargo-vendor" >/dev/null
  "$ROOT/scripts/container-build.sh" \
    --context "$VENDOR_CTX" \
    --builder-base localhost/fhir-rust-toolchain:cached \
    --offline \
    --no-cache \
    --tag localhost/fhir-rust/fhir-axum:offline \
    --no-export
  podman rmi localhost/fhir-rust/fhir-axum:offline >/dev/null 2>&1 || true
  STATUS_OFFLINE="passed"
else
  STATUS_OFFLINE="skipped"
  OFFLINE_NOTE="cargo not installed to generate .cargo-vendor"
  SKIPPED+=("offline-rebuild: $OFFLINE_NOTE")
fi

echo "=== Step 3: Sign, transfer to isolated dir, remove local tag, verify & smoke-test ==="
VERIFY_ARGS=(--bundle-dir "$OUT_DIR" --ephemeral-key)
if [ "$SKIP_DB_UPDATE" -eq 1 ]; then
  VERIFY_ARGS+=(--skip-db-update)
fi
"$ROOT/scripts/container-verify-release.sh" "${VERIFY_ARGS[@]}"
STATUS_VERIFY="passed"

TRANSFER_DIR="$WORK/transferred-host"
TRUST_DIR="$WORK/separate-trust"
mkdir -p "$TRANSFER_DIR" "$TRUST_DIR"
for f in fhir-axum-oci.tar image-digest.txt fhir-axum.cdx.json provenance.json SHA256SUMS SHA256SUMS.sig; do
  cp "$OUT_DIR/$f" "$TRANSFER_DIR/$f"
done
cp "$OUT_DIR/ephemeral.pub" "$TRUST_DIR/trusted-release.pub"
# Remove private key from bundle dir after signing test artifacts.
rm -f "$OUT_DIR/ephemeral"

# Remove local tag so load + smoke-test proves zero registry pull occurs.
podman rmi localhost/fhir-rust/fhir-axum:indep >/dev/null 2>&1 || true

"$ROOT/scripts/container-verify-release.sh" \
  --verify-only \
  --bundle-dir "$TRANSFER_DIR" \
  --trusted-pubkey "$TRUST_DIR/trusted-release.pub" \
  --signer-identity "release@fhir-rust.local"

"$ROOT/scripts/container-smoke-test.sh" \
  --oci-archive "$TRANSFER_DIR/fhir-axum-oci.tar" \
  --no-pull
STATUS_TRANSFER="passed"

echo "=== Step 4: Writing independence report ==="
python3 - "$ROOT/containers/images.lock" "$REPORT" "$STATUS_BUILD" "$STATUS_OFFLINE" "$STATUS_VERIFY" "$STATUS_TRANSFER" "$OFFLINE_NOTE" <<'PY'
import datetime, json, platform, sys

lock_path, report_path, s_build, s_offline, s_verify, s_transfer, offline_note = sys.argv[1:8]
flagged = []
for line in open(lock_path, encoding="utf-8"):
    s = line.strip()
    if not s or s.startswith("#"):
        continue
    parts = [p.strip() for p in s.split("|")]
    if parts[6].startswith("flagged:"):
        flagged.append({
            "key": parts[0],
            "image": f"{parts[1]}:{parts[2]}@{parts[3]}",
            "role": parts[5],
            "flag": parts[6],
        })

skipped = []
if offline_note:
    skipped.append({"check": "offline-rebuild", "reason": offline_note})
if platform.system() != "Linux":
    skipped.append({"check": "mmdebstrap-shared-base", "reason": f"host OS is {platform.system()}; built and tested in Linux CI (containers-ci.yml shared-base job)"})
skipped.append({"check": "multi-arch-second-platform", "reason": f"local host arch is {platform.machine()}; amd64 + arm64 matrix runs in containers-ci.yml"})

report = {
    "timestamp": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "host": {"os": platform.system(), "arch": platform.machine()},
    "checks": {
        "independent_build_and_smoke": s_build,
        "offline_network_none_rebuild": s_offline,
        "sbom_scan_provenance_sign": s_verify,
        "transfer_verify_load_no_pull_smoke": s_transfer,
    },
    "skipped": skipped,
    "remaining_flagged_dependencies": flagged,
}
with open(report_path, "w", encoding="utf-8") as f:
    json.dump(report, f, indent=2)
    f.write("\n")
print(json.dumps(report, indent=2))
PY
