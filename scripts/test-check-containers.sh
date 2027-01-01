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
    "$dst/containers/oracle" \
    "$dst/doc" \
    "$dst/fhir-mariadb/scripts/mariadb" \
    "$dst/fhir-postgresql/scripts/postgres" \
    "$dst/.github/workflows" \
    "$dst/fhir-postgresql/.woodpecker"
  cp "$ROOT/containers/oracle/Containerfile" "$dst/containers/oracle/"
  cp "$ROOT/Containerfile" "$dst/Containerfile"
  cp "$ROOT/.containerignore" "$dst/.containerignore"
  cp "$ROOT/containers/images.lock" "$dst/containers/images.lock"
  cp "$ROOT/containers/exceptions.toml" "$dst/containers/exceptions.toml"
  cp "$ROOT/doc/containerization-with-podman.md" "$dst/doc/containerization-with-podman.md"
  cp "$ROOT/fhir-mariadb/scripts/db.sh" "$dst/fhir-mariadb/scripts/db.sh"
  cp "$ROOT/fhir-mariadb/scripts/mariadb/Containerfile" "$dst/fhir-mariadb/scripts/mariadb/"
  cp "$ROOT/fhir-postgresql/scripts/db.sh" "$dst/fhir-postgresql/scripts/db.sh"
  cp "$ROOT/fhir-postgresql/scripts/postgres/Containerfile" "$dst/fhir-postgresql/scripts/postgres/"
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
    ("usr/lib/x86_64-linux-gnu/libaio.so.1", b"elf-aio"),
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
    for pkg in ("base-files", "ca-certificates", "libaio1", "libc6", "tzdata"):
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

Package: libaio1
Status: install ok installed
Architecture: amd64
Version: 0.3.113-4
Depends: libc6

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
    "var/lib/dpkg/info/libaio1:amd64.list": "/lib/x86_64-linux-gnu/libaio.so.1\n",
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
    add_file(tf, "usr/lib/x86_64-linux-gnu/libaio.so.1", b"elf-aio")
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

# 16. Changing a dependency's status cannot remove the registry flag.
make_fixture "$TMP/m16"
printf 'unflagged | docker.io/library/example | latest | sha256:%064d | fixture | test | independent\n' 0 >> "$TMP/m16/containers/images.lock"
expect_fail "unflagged Docker Hub dependency" "$TMP/m16" "must be flagged"

# 17. Plain YAML cannot represent a Rust module filter followed by a space.
make_fixture "$TMP/m17"
printf 'steps:\n  - commands:\n      - cargo test -- audit:: --nocapture\n' > "$TMP/m17/fhir-postgresql/.woodpecker/database.yaml"
expect_fail "unquoted Rust module filter" "$TMP/m17" "quote the Cargo command"

# 18. Even another valid pinned image may lack the Fedora bootstrap tools.
make_fixture "$TMP/m18"
cp fhir-postgresql/.woodpecker/ci.yaml "$TMP/m18/fhir-postgresql/.woodpecker/"
sed -i.bak 's|registry.fedoraproject.org/fedora:43|docker.io/library/rust:1|' "$TMP/m18/fhir-postgresql/.woodpecker/ci.yaml"
expect_fail "wrong Woodpecker Rust image" "$TMP/m18" "require the locked Fedora image"

# 19. A copied port command can pass in the wrong workspace.
make_fixture "$TMP/m19"
cp fhir-postgresql/.woodpecker/ci.yaml "$TMP/m19/fhir-postgresql/.woodpecker/"
sed -i.bak 's/woodpecker-rust.sh fhir-postgresql/woodpecker-rust.sh fhir-sqlite/' "$TMP/m19/fhir-postgresql/.woodpecker/ci.yaml"
expect_fail "wrong Rust workspace" "$TMP/m19" "must bootstrap Rust for fhir-postgresql"

# 20–21. The PostgreSQL fixture is built locally. Check the image it
# actually starts from and the UID that receives the TLS test key.
make_fixture "$TMP/m20"
sed -i.bak 's/@sha256:.*$//' "$TMP/m20/fhir-postgresql/scripts/postgres/Containerfile"
expect_fail "unpinned PostgreSQL base" "$TMP/m20" "locked independent base"
make_fixture "$TMP/m21"
sed -i.bak 's/USER 26:26/USER 0:0/' "$TMP/m21/fhir-postgresql/scripts/postgres/Containerfile"
expect_fail "root PostgreSQL server" "$TMP/m21" "postgres-test must run as 26:26"

# 22. A valid digest for a different distribution is still the wrong base.
make_fixture "$TMP/m22"
cp "$TMP/m22/fhir-postgresql/scripts/postgres/Containerfile" "$TMP/m22/fhir-mariadb/scripts/mariadb/"
expect_fail "wrong MariaDB base" "$TMP/m22" "mariadb-test must use the locked independent base"

# 23–26. The glibc variant keeps a local runtime and checks the client ZIP
# before extraction on either architecture.
make_fixture "$TMP/m23"
sed -i.bak 's/sha256sum -c -/cat/g' "$TMP/m23/containers/oracle/Containerfile"
expect_fail "unchecked Instant Client" "$TMP/m23" "verification before extraction"

make_fixture "$TMP/m24"
sed -i.bak 's|localhost/fhir-rust/debian-base:bookworm|scratch|' "$TMP/m24/containers/oracle/Containerfile"
expect_fail "static Oracle base" "$TMP/m24" "local Debian bookworm base"

make_fixture "$TMP/m25"
sed -i.bak 's/USER 65532:65532/USER 0:0/' "$TMP/m25/containers/oracle/Containerfile"
expect_fail "root Oracle runtime" "$TMP/m25" "Oracle runtime must run as 65532:65532"

make_fixture "$TMP/m26"
sed -i.bak 's/FHIR_AXUM_BACKEND=oracle/FHIR_AXUM_ORACLE_R5_PASSWORD=bad/' "$TMP/m26/containers/oracle/Containerfile"
expect_fail "embedded Oracle password" "$TMP/m26" "secret-like ARG or ENV"

# 27–31. A base nobody listed, a builder argument that replaces the pinned
# stage, and a database published to every interface by default.
make_fixture "$TMP/m27"
sed -i.bak 's|^FROM registry.fedoraproject.org/fedora:43@sha256:[0-9a-f]*|FROM quay.io/example/unlisted:1@sha256:0000000000000000000000000000000000000000000000000000000000000000|' "$TMP/m27/Containerfile"
expect_fail "unlisted Containerfile base" "$TMP/m27" "not listed in containers/images.lock"

make_fixture "$TMP/m28"
sed -i.bak 's|^ARG BUILDER_BASE=toolchain$|ARG BUILDER_BASE=quay.io/example/rust:latest|' "$TMP/m28/Containerfile"
expect_fail "unpinned BUILDER_BASE default" "$TMP/m28" "BUILDER_BASE default must be an earlier stage"

make_fixture "$TMP/m29"
sed -i.bak '/^ARG BUILDER_BASE=toolchain$/d' "$TMP/m29/Containerfile"
expect_fail "BUILDER_BASE without a default" "$TMP/m29" "BUILDER_BASE default must be an earlier stage"

make_fixture "$TMP/m30"
sed -i.bak 's|FHIR_POSTGRESQL_BIND:-127.0.0.1|FHIR_POSTGRESQL_BIND:-0.0.0.0|' "$TMP/m30/fhir-postgresql/scripts/db.sh"
expect_fail "public default bind" "$TMP/m30" "BIND must default to loopback"

make_fixture "$TMP/m31"
sed -i.bak '/^BIND=/d' "$TMP/m31/fhir-postgresql/scripts/db.sh"
expect_fail "publish through an unset BIND" "$TMP/m31" "BIND must default to loopback"

# Both MySQL pins are valid lock entries. A swap would pass the digest
# check but run the wrong CPU architecture. Exercise db.sh without a daemon.
mkdir "$TMP/bin"
cat > "$TMP/bin/uname" <<'SH'
#!/usr/bin/env bash
echo "$TEST_ARCH"
SH
cat > "$TMP/bin/podman" <<'SH'
#!/usr/bin/env bash
case "$1" in
  info)
    case "${3:-}" in
      '{{.Host.Security.Rootless}}') echo true ;;
      '{{.Host.Arch}}') echo "$TEST_ARCH" ;;
    esac ;;
  image)
    [ "${2:-}" != exists ] || exit 1
    echo "$TEST_BASE_ARCH" ;;
  pull) printf '%s\n' "$@" > "$TEST_ARGS.pull" ;;
  ps) if [ "${TEST_RUNNING:-}" = yes ]; then echo running; fi ;;
  exec) touch "$TEST_ARGS.probed" ;;
  build) printf '%s\n' "$@" > "$TEST_ARGS.build" ;;
  run) printf '%s\n' "$@" > "$TEST_ARGS" ;;
  *) exit 1 ;;
esac
SH
chmod +x "$TMP/bin/uname" "$TMP/bin/podman"

check_mysql_image() {
  local arch="$1" key="$2" override="${3:-}" expected
  expected="$(awk -F ' *\\| *' -v key="$key" '$1 == key {print $2 ":" $3 "@" $4}' containers/images.lock)"
  [ -n "$expected" ]
  TEST_ARCH="$arch" TEST_ARGS="$TMP/run-$arch" PATH="$TMP/bin:$PATH" \
    FHIR_MYSQL_IMAGE="$override" FHIR_MYSQL_BIND="" \
    bash fhir-mysql/scripts/db.sh up >/dev/null
  [ "$(tail -1 "$TMP/run-$arch")" = "$expected" ] || {
    echo "FAIL: wrong MySQL image for $arch (expected $key)" >&2
    exit 1
  }
  grep -Fxq 'MYSQL_ROOT_HOST=%' "$TMP/run-$arch"
  grep -Fxq '127.0.0.1:13306:3306' "$TMP/run-$arch"
}
check_mysql_image x86_64 mysql-test-amd64
check_mysql_image arm64 mysql-test-arm64
amd64="$(tail -1 "$TMP/run-x86_64")"
check_mysql_image aarch64 mysql-test-amd64 "$amd64"
echo "ok   MySQL native image selection, override and loopback TCP settings"

# The host can be a different architecture from the Podman machine. Use
# the engine's platform even if another variant is cached (T11.10).
check_build() {
  local port="$1" directory="$2" version="$3" binding="$4" arch args
  local image="localhost/fhir-rust/$directory-test:$version" launcher
  launcher="fhir-$(echo "$port" | tr '[:upper:]' '[:lower:]')/scripts/db.sh"
  for arch in arm64 amd64; do
    args="$TMP/$directory-$arch"
    TEST_ARCH="$arch" TEST_ARGS="$args" PATH="$TMP/bin:$PATH" \
      env "FHIR_${port}_BIND=" "FHIR_${port}_IMAGE=" bash "$launcher" up >/dev/null
    grep -Fxq "linux/$arch" "$args.build"
    grep -Fxq "scripts/$directory/Containerfile" "$args.build"
    grep -Fxq "$image" "$args.build"
    for arg in --read-only --cap-drop=ALL --security-opt=no-new-privileges "$binding"; do
      grep -Fxq -- "$arg" "$args"
    done
    [ "$(tail -1 "$args")" = "$image" ]
  done
  args="$TMP/$directory-running"
  TEST_RUNNING=yes TEST_ARGS="$args" PATH="$TMP/bin:$PATH" bash "$launcher" up >/dev/null
  if [ ! -f "$args.probed" ] || [ -f "$args" ] || [ -f "$args.build" ]; then
    echo "FAIL: $port up must check readiness of an existing server without restarting it" >&2
    exit 1
  fi
  args="$TMP/$directory-override"
  TEST_ARGS="$args" PATH="$TMP/bin:$PATH" \
    env "FHIR_${port}_IMAGE=localhost/fixture:$version" bash "$launcher" up >/dev/null
  test ! -e "$args.build"
  [ "$(tail -1 "$args")" = "localhost/fixture:$version" ]
}
check_build POSTGRESQL postgres 19 127.0.0.1:15432:5432
check_build MARIADB mariadb 11.4 127.0.0.1:13307:3306
# The locally assembled Debian base must never be fetched from a registry.
# The online branch may pull the pinned builder. Offline must do neither.
check_oracle_build() {
  local arch="$1" args="$TMP/oracle-$1" builder
  builder="$(awk -F ' *\\| *' '$1 == "mariadb-test" {print $2 ":" $3 "@" $4}' containers/images.lock)"
  TEST_ARCH="$arch" TEST_BASE_ARCH="$arch" TEST_ARGS="$args" PATH="$TMP/bin:$PATH" \
    containers/oracle/build.sh
  grep -Fxq "linux/$arch" "$args.pull"
  grep -Fxq "$builder" "$args.pull"
  grep -Fxq -- '--pull=never' "$args.build"
  TEST_ARCH="$arch" TEST_BASE_ARCH="$arch" TEST_ARGS="$args-offline" PATH="$TMP/bin:$PATH" \
    containers/oracle/build.sh --offline
  test ! -e "$args-offline.pull"
  for arg in "linux/$arch" --pull=never --network=none containers/oracle/Containerfile; do
    grep -Fxq -- "$arg" "$args-offline.build"
  done
}
check_oracle_build arm64
check_oracle_build amd64
if TEST_ARCH=arm64 TEST_BASE_ARCH=amd64 TEST_ARGS="$TMP/mismatch" PATH="$TMP/bin:$PATH" \
    containers/oracle/build.sh >"$TMP/mismatch.log" 2>&1; then
  echo "FAIL: Oracle accepted a base built for the wrong architecture" >&2
  exit 1
fi
grep -Fq 'native Bookworm base' "$TMP/mismatch.log"
test ! -e "$TMP/mismatch.pull"
test ! -e "$TMP/mismatch.build"
echo "OK: 31 mutation assertions, database launchers and Oracle image build checks passed."
