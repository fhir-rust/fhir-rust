#!/usr/bin/env bash
# Mutation self-test for scripts/check-containers.sh (T11.10).
# Proves each policy rule actually catches violations in isolated fixture trees.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"
CHECK="$ROOT/scripts/check-containers.sh"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

make_fixture() {
  local dst="$1"
  rm -rf "$dst"
  mkdir -p \
    "$dst/containers" \
    "$dst/doc" \
    "$dst/fhir-postgresql/scripts" \
    "$dst/.github/workflows" \
    "$dst/fhir-postgresql/.woodpecker"
  cp "$ROOT/Containerfile" "$dst/Containerfile"
  cp "$ROOT/.containerignore" "$dst/.containerignore"
  cp "$ROOT/containers/images.lock" "$dst/containers/images.lock"
  cp "$ROOT/containers/exceptions.toml" "$dst/containers/exceptions.toml"
  cp "$ROOT/doc/containerization-with-podman.md" "$dst/doc/containerization-with-podman.md"
  cp "$ROOT/fhir-postgresql/scripts/db.sh" "$dst/fhir-postgresql/scripts/db.sh"
}

expect_fail() {
  local name="$1" dst="$2" needle="$3"
  local out
  if out="$("$CHECK" "$dst" 2>&1)"; then
    echo "FAIL: mutation '$name' unexpectedly PASSED" >&2
    exit 1
  fi
  if ! grep -qF "$needle" <<< "$out"; then
    echo "FAIL: mutation '$name' failed for wrong reason (expected '$needle'):" >&2
    printf '%s\n' "$out" >&2
    exit 1
  fi
  echo "ok   mutation caught: $name"
}

# Baseline clean fixture must pass.
make_fixture "$TMP/base"
"$CHECK" "$TMP/base" >/dev/null
echo "ok   clean fixture passes"

# 1. Unpinned FROM image in Containerfile.
make_fixture "$TMP/m1"
sed -i.bak 's|@sha256:[0-9a-f]\{64\}||' "$TMP/m1/Containerfile"
expect_fail "unpinned Containerfile FROM" "$TMP/m1" "must be fully qualified and @sha256-pinned"

# 2. docker.io FROM image in Containerfile.
make_fixture "$TMP/m2"
sed -i.bak 's|registry.fedoraproject.org/fedora:43@sha256:[0-9a-f]\{64\}|docker.io/library/fedora:43@sha256:540a478fc25d266a6c63f13050b6dfd6232e9937c8af9025e7eb3c4e6e7d8a51|' "$TMP/m2/Containerfile"
expect_fail "docker.io in Containerfile" "$TMP/m2" "must not depend on Docker Hub or Google"

# 3. Root USER 0:0 in final stage.
make_fixture "$TMP/m3"
sed -i.bak 's|USER 65532:65532|USER 0:0|' "$TMP/m3/Containerfile"
expect_fail "root USER 0:0" "$TMP/m3" "non-root numeric USER"

# 4. Shell-form ENTRYPOINT in final stage.
make_fixture "$TMP/m4"
sed -i.bak 's|ENTRYPOINT \["/usr/local/bin/fhir_axum-cli"\]|ENTRYPOINT /usr/local/bin/fhir_axum-cli start|' "$TMP/m4/Containerfile"
expect_fail "shell-form ENTRYPOINT" "$TMP/m4" "exec-form JSON array ENTRYPOINT"

# 5. Non-loopback port publish in db.sh.
make_fixture "$TMP/m5"
# shellcheck disable=SC2016
sed -i.bak 's|-p "${BIND}:${PORT}:5432"|-p "${PORT}:5432"|' "$TMP/m5/fhir-postgresql/scripts/db.sh"
expect_fail "non-loopback db.sh port" "$TMP/m5" "non-loopback port publish"

# 6. Unpinned image in GitHub workflow.
make_fixture "$TMP/m6"
printf 'jobs:\n  db:\n    services:\n      pg:\n        image: postgres:19\n' > "$TMP/m6/.github/workflows/bad.yml"
expect_fail "unpinned workflow image" "$TMP/m6" "must be fully qualified and @sha256-pinned"

# 7. docker CLI call in GitHub workflow.
make_fixture "$TMP/m7"
printf 'jobs:\n  db:\n    steps:\n      - run: docker exec foo bar\n' > "$TMP/m7/.github/workflows/bad.yml"
expect_fail "docker exec in workflow" "$TMP/m7" "must use podman, not docker CLI"

# 8. Expired exception in containers/exceptions.toml.
make_fixture "$TMP/m8"
cat >> "$TMP/m8/containers/exceptions.toml" <<'TOML'
[[exception]]
id = "CVE-2020-0001"
package = "foo"
reason = "old"
owner = "owner"
mitigation = "none"
expires = "2020-01-01"
TOML
expect_fail "expired exception" "$TMP/m8" "expired on 2020-01-01"

# 9. Exception missing owner.
make_fixture "$TMP/m9"
cat >> "$TMP/m9/containers/exceptions.toml" <<'TOML'
[[exception]]
id = "CVE-2026-0002"
package = "bar"
reason = "unfixed"
owner = ""
mitigation = "read-only"
expires = "2099-01-01"
TOML
expect_fail "ownerless exception" "$TMP/m9" "missing required field 'owner'"

# 10. Missing inventory doc entry.
make_fixture "$TMP/m10"
printf '# Empty\n' > "$TMP/m10/doc/containerization-with-podman.md"
expect_fail "missing inventory entry" "$TMP/m10" "missing from inventory"

# 11. Forbidden root Dockerfile.
make_fixture "$TMP/m11"
printf 'FROM scratch\n' > "$TMP/m11/Dockerfile"
expect_fail "root Dockerfile" "$TMP/m11" "forbidden Docker filename"

# 12–14. Multi-layer Debian shared base verification self-tests (T11.10).
make_debian_fixture() {
  local dst="$1" user="$2" extra_path="${3:-}"
  rm -rf "$dst"
  mkdir -p "$dst"
  python3 - "$dst/debian-base-oci.tar" "$dst/debian-base-manifest.txt" "$user" "$extra_path" <<'PY'
import hashlib, io, json, sys, tarfile

archive_path, manifest_path, user, extra_path = sys.argv[1:5]

def make_tar(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for name, data in entries:
            ti = tarfile.TarInfo(name=name)
            ti.size = len(data)
            ti.mode = 0o644
            tf.addfile(ti, io.BytesIO(data))
    return buf.getvalue()

layer0_entries = [
    ("etc/ssl/certs/ca-certificates.crt", b"cert\n"),
    ("etc/passwd", b"fhir:x:65532:65532::/var/lib/fhir-axum:/sbin/nologin\n"),
    ("etc/group", b"fhir:x:65532:\n"),
    ("etc/nsswitch.conf", b"hosts: files dns\n"),
]
if extra_path:
    layer0_entries.append((extra_path, b"forbidden\n"))
layer0 = make_tar(layer0_entries)
layer1 = make_tar([("usr/share/doc/base-manifest.txt", b"base-files\t1\tamd64\n")])
config = json.dumps({"config": {"User": user}}).encode("utf-8")

def sha(data):
    return hashlib.sha256(data).hexdigest()

d0, d1, dc = sha(layer0), sha(layer1), sha(config)
manifest = json.dumps({
    "schemaVersion": 2,
    "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": f"sha256:{dc}", "size": len(config)},
    "layers": [
        {"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": f"sha256:{d0}", "size": len(layer0)},
        {"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": f"sha256:{d1}", "size": len(layer1)},
    ],
}).encode("utf-8")
dm = sha(manifest)
index = json.dumps({
    "schemaVersion": 2,
    "manifests": [{"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": f"sha256:{dm}", "size": len(manifest)}],
}).encode("utf-8")

with tarfile.open(archive_path, "w") as tf:
    for name, data in (
        ("index.json", index),
        (f"blobs/sha256/{dm}", manifest),
        (f"blobs/sha256/{dc}", config),
        (f"blobs/sha256/{d0}", layer0),
        (f"blobs/sha256/{d1}", layer1),
    ):
        ti = tarfile.TarInfo(name=name)
        ti.size = len(data)
        ti.mode = 0o644
        tf.addfile(ti, io.BytesIO(data))

with open(manifest_path, "w", encoding="utf-8") as mf:
    for pkg in ("base-files", "ca-certificates", "libc6", "tzdata"):
        mf.write(f"{pkg}\t1.0\tamd64\n")
PY
}

TEST_BASE="$ROOT/containers/base/test-debian-base.sh"
make_debian_fixture "$TMP/db-ok" "65532:65532"
BASE_ARCHIVE="$TMP/db-ok/debian-base-oci.tar" MANIFEST="$TMP/db-ok/debian-base-manifest.txt" \
  "$TEST_BASE" --skip-trivy >/dev/null
echo "ok   clean 2-layer debian base fixture passes"

make_debian_fixture "$TMP/db-root" "0:0"
if out="$(BASE_ARCHIVE="$TMP/db-root/debian-base-oci.tar" MANIFEST="$TMP/db-root/debian-base-manifest.txt" "$TEST_BASE" --skip-trivy 2>&1)"; then
  echo "FAIL: debian base mutation 'root user' unexpectedly PASSED" >&2
  exit 1
fi
if ! grep -qF "expected User 65532:65532" <<< "$out"; then
  echo "FAIL: debian base mutation 'root user' failed for wrong reason: $out" >&2
  exit 1
fi
echo "ok   mutation caught: debian base root user"

make_debian_fixture "$TMP/db-apt" "65532:65532" "usr/bin/apt"
if out="$(BASE_ARCHIVE="$TMP/db-apt/debian-base-oci.tar" MANIFEST="$TMP/db-apt/debian-base-manifest.txt" "$TEST_BASE" --skip-trivy 2>&1)"; then
  echo "FAIL: debian base mutation 'usr/bin/apt' unexpectedly PASSED" >&2
  exit 1
fi
if ! grep -qF "unexpected build/package tool usr/bin/apt" <<< "$out"; then
  echo "FAIL: debian base mutation 'usr/bin/apt' failed for wrong reason: $out" >&2
  exit 1
fi
echo "ok   mutation caught: debian base usr/bin/apt"

echo "OK: test-check-containers passed all 14 mutation assertions."
