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

# 15. Sliced merged-/usr bootstrap preserves glibc + CA and strips apt/bash.
mkdir -p "$TMP/db-slice"
python3 - "$TMP/db-slice/bootstrap.tar" <<'PY'
import io, tarfile

bootstrap_path = __import__("sys").argv[1]
status = """Package: base-files
Status: install ok installed
Architecture: amd64
Version: 12.4+deb12u15
Pre-Depends: awk

Package: ca-certificates
Status: install ok installed
Architecture: amd64
Version: 20250419~deb12u2
Depends: openssl (>= 1.1.1), debconf (>= 0.5) | debconf-2.0

Package: libc6
Status: install ok installed
Architecture: amd64
Version: 2.36-9+deb12u15
Depends: libgcc-s1

Package: libgcc-s1
Status: install ok installed
Architecture: amd64
Version: 12.2.0-14+deb12u1

Package: tzdata
Status: install ok installed
Architecture: amd64
Version: 2026f-0+deb12u1
Depends: debconf (>= 0.5) | debconf-2.0

Package: openssl
Status: install ok installed
Architecture: amd64
Version: 3.0.22-1~deb12u2
Depends: libc6 (>= 2.34)

Package: apt
Status: install ok installed
Architecture: amd64
Version: 2.6.1

Package: bash
Status: install ok installed
Architecture: amd64
Version: 5.2.15-2
"""

lists = {
    "var/lib/dpkg/info/base-files.list": "/etc/os-release\n/etc/debian_version\n",
    "var/lib/dpkg/info/ca-certificates.list": "/etc/ssl/certs/ca-certificates.crt\n",
    "var/lib/dpkg/info/libc6:amd64.list": "/lib/x86_64-linux-gnu/libc.so.6\n",
    "var/lib/dpkg/info/libgcc-s1:amd64.list": "/lib/x86_64-linux-gnu/libgcc_s.so.1\n",
    "var/lib/dpkg/info/tzdata.list": "/usr/share/zoneinfo/UTC\n",
    "var/lib/dpkg/info/openssl.list": "/usr/bin/openssl\n",
    "var/lib/dpkg/info/apt.list": "/usr/bin/apt\n",
    "var/lib/dpkg/info/bash.list": "/usr/bin/bash\n",
}

ca_pem = ("-----BEGIN CERTIFICATE-----\n" + ("A" * 64 + "\n") * 32 + "-----END CERTIFICATE-----\n").encode("utf-8")

def add_file(tf, name, data, mode=0o644):
    ti = tarfile.TarInfo(name=name)
    ti.size = len(data)
    ti.mode = mode
    tf.addfile(ti, io.BytesIO(data))

def add_dir(tf, name, mode=0o755):
    ti = tarfile.TarInfo(name=name)
    ti.type = tarfile.DIRTYPE
    ti.mode = mode
    tf.addfile(ti)

def add_sym(tf, name, target):
    ti = tarfile.TarInfo(name=name)
    ti.type = tarfile.SYMTYPE
    ti.linkname = target
    ti.mode = 0o777
    tf.addfile(ti)

with tarfile.open(bootstrap_path, "w") as tf:
    for d in ("etc", "etc/ssl", "etc/ssl/certs", "usr", "usr/bin", "usr/lib", "usr/lib/x86_64-linux-gnu", "usr/share", "usr/share/zoneinfo", "var", "var/lib", "var/lib/dpkg", "var/lib/dpkg/info"):
        add_dir(tf, d)
    add_sym(tf, "lib", "usr/lib")
    add_file(tf, "etc/os-release", b'ID=debian\nVERSION_ID="12"\n')
    add_file(tf, "etc/debian_version", b"12.10\n")
    add_file(tf, "etc/ssl/certs/ca-certificates.crt", ca_pem)
    add_file(tf, "usr/lib/x86_64-linux-gnu/libc.so.6", b"elf-libc", 0o755)
    add_file(tf, "usr/lib/x86_64-linux-gnu/libgcc_s.so.1", b"elf-gcc", 0o644)
    add_file(tf, "usr/share/zoneinfo/UTC", b"TZif2")
    add_file(tf, "usr/bin/openssl", b"elf-openssl", 0o755)
    add_file(tf, "usr/bin/apt", b"forbidden-apt", 0o755)
    add_file(tf, "usr/bin/bash", b"forbidden-bash", 0o755)
    add_file(tf, "var/lib/dpkg/status", status.encode("utf-8"))
    for k, v in lists.items():
        add_file(tf, k, v.encode("utf-8"))
PY

"$ROOT/containers/base/build-debian-base.sh" --slice-only \
  "$TMP/db-slice/bootstrap.tar" \
  "$TMP/db-slice/rootfs.tar" \
  "$TMP/db-slice/debian-base-manifest.txt" >/dev/null

python3 - "$TMP/db-slice/rootfs.tar" "$TMP/db-slice/debian-base-oci.tar" <<'PY'
import hashlib, io, json, sys, tarfile

rootfs_path, oci_path = sys.argv[1:3]
layer = open(rootfs_path, "rb").read()
with tarfile.open(fileobj=io.BytesIO(layer), mode="r:") as rf:
    names = {n.lstrip("./") for n in rf.getnames()}
assert "usr/lib/x86_64-linux-gnu/libc.so.6" in names, f"missing libc in {sorted(names)}"
assert "lib" in names, f"missing lib symlink in {sorted(names)}"
assert "usr/bin/apt" not in names, "apt leaked into sliced rootfs"
assert "usr/bin/bash" not in names, "bash leaked into sliced rootfs"
assert "etc/ssl/certs/ca-certificates.crt" in names, "missing CA bundle"

config = json.dumps({"config": {"User": "65532:65532"}}).encode("utf-8")
def sha(b):
    return hashlib.sha256(b).hexdigest()
dl, dc = sha(layer), sha(config)
manifest = json.dumps({
    "schemaVersion": 2,
    "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": f"sha256:{dc}", "size": len(config)},
    "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar", "digest": f"sha256:{dl}", "size": len(layer)}],
}).encode("utf-8")
dm = sha(manifest)
index = json.dumps({
    "schemaVersion": 2,
    "manifests": [{"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": f"sha256:{dm}", "size": len(manifest)}],
}).encode("utf-8")
with tarfile.open(oci_path, "w") as tf:
    for name, data in (
        ("index.json", index),
        (f"blobs/sha256/{dm}", manifest),
        (f"blobs/sha256/{dc}", config),
        (f"blobs/sha256/{dl}", layer),
    ):
        ti = tarfile.TarInfo(name=name)
        ti.size = len(data)
        ti.mode = 0o644
        tf.addfile(ti, io.BytesIO(data))
PY

BASE_ARCHIVE="$TMP/db-slice/debian-base-oci.tar" MANIFEST="$TMP/db-slice/debian-base-manifest.txt" \
  "$TEST_BASE" --skip-trivy >/dev/null
echo "ok   debian base --slice-only preserves merged-/usr glibc+CA and strips apt/bash"

echo "OK: test-check-containers passed all 15 mutation assertions."
