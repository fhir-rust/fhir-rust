#!/usr/bin/env bash
# Self-test for bin/cargo-dist-apt (T11.10).
#
# Uses stubbed `cargo`/`zig` and a local bare Git remote with an ephemeral
# Ed25519 GPG key. Exercises real `dpkg-deb`, `dpkg-scanpackages` (falling back
# to a minimal stub if dpkg-dev is absent), `gpg`, and signed `git commit -S`.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/bin/cargo-dist-apt"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-cargo-dist-apt.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

mkdir -p "$TMP/bin" "$TMP/project/fhir/fhir-cli" "$TMP/project/fhir-axum" "$TMP/gnupg" "$TMP/seed"
chmod 700 "$TMP/gnupg"

touch "$TMP/project/fhir/Cargo.toml" "$TMP/project/fhir/Cargo.lock"
touch "$TMP/project/fhir-axum/Cargo.toml" "$TMP/project/fhir-axum/Cargo.lock"
cat > "$TMP/project/dist-workspace.toml" <<'EOF'
[workspace]
members = ["cargo:fhir", "cargo:fhir-axum"]
EOF

export GNUPGHOME="$TMP/gnupg"
export GIT_CONFIG_GLOBAL="$TMP/gitconfig"
export GIT_CONFIG_NOSYSTEM=1

# Helper: build a minimal valid .deb archive using stdlib Python.
make_deb() {
  python3 - "$1" "$2" "$3" "$4" <<'PY'
import gzip, io, pathlib, sys, tarfile
out_path, pkg, ver, arch = sys.argv[1:]
ctrl = (
    f"Package: {pkg}\n"
    f"Version: {ver}\n"
    f"Architecture: {arch}\n"
    "Maintainer: Test <test@example.invalid>\n"
    "Section: utils\n"
    "Priority: optional\n"
    "Description: test package\n"
).encode()

def tar_gz(items):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for name, data, mode in items:
            info = tarfile.TarInfo("./" + name)
            info.mode, info.uname, info.gname = mode, "root", "root"
            if data is None:
                info.type = tarfile.DIRTYPE
                tar.addfile(info)
            else:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), mtime=0)

def ar(members):
    out = bytearray(b"!<arch>\n")
    for name, data in members:
        hdr = f"{name:<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n"
        out += hdr.encode("ascii") + data + (b"\n" if len(data) % 2 else b"")
    return bytes(out)

pathlib.Path(out_path).write_bytes(ar([
    ("debian-binary", b"2.0\n"),
    ("control.tar.gz", tar_gz([("control", ctrl, 0o644)])),
    ("data.tar.gz", tar_gz([("usr/", None, 0o755), ("usr/bin/", None, 0o755)])),
]))
PY
}

# Create ephemeral GPG signing key.
gpg --batch --passphrase "" --quick-generate-key \
  "APT Test <apt-test@example.invalid>" ed25519 sign 1d >/dev/null 2>&1
FPR="$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ { print $10; exit }')"
[ -n "$FPR" ] || { echo "FAIL: could not extract ephemeral GPG fingerprint" >&2; exit 1; }

cat > "$GIT_CONFIG_GLOBAL" <<EOF
[user]
    name = APT Test
    email = apt-test@example.invalid
    signingkey = $FPR
[commit]
    gpgsign = true
[gpg]
    program = gpg
[init]
    defaultBranch = main
EOF

# Seed a bare remote APT repo with one legacy pool/ .deb and a workflow file.
git init --bare -b main "$TMP/remote-apt.git" >/dev/null
git -C "$TMP/seed" init -b main >/dev/null
mkdir -p "$TMP/seed/pool/main/f/fhir" "$TMP/seed/.github/workflows"
make_deb "$TMP/seed/pool/main/f/fhir/fhir_0.2.0-1_amd64.deb" "fhir" "0.2.0-1" "amd64"
printf 'name: test\n' > "$TMP/seed/.github/workflows/test.yml"
printf 'old key\n' > "$TMP/seed/fhir-cli.asc"
make_deb "$TMP/seed/fhir-cli_0.3.1_amd64.deb" "fhir" "0.3.1-1" "amd64"
git -C "$TMP/seed" add -A
git -C "$TMP/seed" commit -m "seed legacy repo" >/dev/null
git -C "$TMP/seed" remote add origin "file://$TMP/remote-apt.git"
git -C "$TMP/seed" push -u origin main >/dev/null 2>&1

# Stub cargo, zig, and (if absent) dpkg-deb / dpkg-scanpackages.
cat > "$TMP/bin/zig" <<'EOF'
#!/bin/sh
echo "0.14.0"
EOF
chmod +x "$TMP/bin/zig"

cat > "$TMP/bin/cargo" <<'EOF'
#!/bin/sh
set -eu
case "${1:-}" in
  --list)
    cat <<'LIST'
    dist
    deb
    zigbuild
LIST
    ;;
  dist)
    shift
    case "${1:-}" in
      plan)
        cat <<'JSON'
{
  "releases": [
    {"app_name": "fhir-cli", "app_version": "0.3.1"},
    {"app_name": "fhir-axum", "app_version": "0.7.2"}
  ]
}
JSON
        ;;
      build)
        echo "$*" >> "$STUB_LOG"
        ;;
      *)
        exit 64
        ;;
    esac
    ;;
  metadata)
    shift
    manifest=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --manifest-path) manifest="$2"; shift ;;
      esac
      shift
    done
    case "$manifest" in
      fhir/Cargo.toml)
        cat <<'JSON'
{"packages":[{"name":"fhir-cli","repository":"https://github.com/fhir-rust/fhir-rust/"}]}
JSON
        ;;
      fhir-axum/Cargo.toml)
        cat <<'JSON'
{"packages":[{"name":"fhir-axum","repository":"https://github.com/fhir-rust/fhir-rust/"}]}
JSON
        ;;
      *)
        echo '{"packages":[]}'
        ;;
    esac
    ;;
  deb)
    shift
    manifest=""
    pkg=""
    target=""
    out=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --manifest-path) manifest="$2"; shift ;;
        --package) pkg="$2"; shift ;;
        --target) target="$2"; shift ;;
        --output) out="$2"; shift ;;
      esac
      shift
    done
    case "$pkg" in
      fhir-cli) deb_name="fhir"; ver="0.3.1-1" ;;
      fhir-axum) deb_name="fhir-axum"; ver="0.7.2-1" ;;
      *) exit 65 ;;
    esac
    echo "$pkg $manifest" >> "$STUB_LOG"
    case "$target" in
      x86_64-unknown-linux-gnu) arch="amd64" ;;
      aarch64-unknown-linux-gnu) arch="arm64" ;;
      *) exit 66 ;;
    esac
    python3 - "$out" "$deb_name" "$ver" "$arch" <<'PY'
import gzip, io, pathlib, sys, tarfile
out_path, pkg, ver, arch = sys.argv[1:]
ctrl = (
    f"Package: {pkg}\n"
    f"Version: {ver}\n"
    f"Architecture: {arch}\n"
    "Maintainer: Test <test@example.invalid>\n"
    "Section: utils\n"
    "Priority: optional\n"
    "Description: stub\n"
).encode()
def tar_gz(items):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for name, data, mode in items:
            info = tarfile.TarInfo("./" + name)
            info.mode, info.uname, info.gname = mode, "root", "root"
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), mtime=0)
def ar(members):
    out = bytearray(b"!<arch>\n")
    for name, data in members:
        hdr = f"{name:<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n"
        out += hdr.encode("ascii") + data + (b"\n" if len(data) % 2 else b"")
    return bytes(out)
pathlib.Path(out_path).write_bytes(ar([
    ("debian-binary", b"2.0\n"),
    ("control.tar.gz", tar_gz([("control", ctrl, 0o644)])),
    ("data.tar.gz", tar_gz([("usr/bin/stub", b"bin", 0o755)])),
]))
PY
    ;;
  *)
    exit 64
    ;;
esac
EOF
chmod +x "$TMP/bin/cargo"

if ! command -v dpkg-scanpackages >/dev/null 2>&1; then
  cat > "$TMP/bin/dpkg-scanpackages" <<'EOF'
#!/usr/bin/env python3
import hashlib, io, pathlib, sys, tarfile
args = sys.argv[1:]
arch_filter = None
if "--arch" in args:
    i = args.index("--arch")
    arch_filter = args[i + 1]
    del args[i:i + 2]
root = pathlib.Path([a for a in args if not a.startswith("-")][0])
def control_of(p):
    blob, at = p.read_bytes(), 8
    while at < len(blob):
        name = blob[at:at + 16].decode().strip()
        size = int(blob[at + 48:at + 58])
        body = blob[at + 60:at + 60 + size]
        if name == "control.tar.gz":
            with tarfile.open(fileobj=io.BytesIO(body), mode="r:gz") as tar:
                return tar.extractfile("./control").read().decode()
        at += 60 + size + size % 2
    raise RuntimeError(f"no control.tar.gz in {p}")
out = []
for p in sorted(root.rglob("*.deb")):
    if ".git" in p.parts:
        continue
    ctrl = control_of(p)
    if arch_filter and f"Architecture: {arch_filter}\n" not in ctrl:
        continue
    data = p.read_bytes()
    out.append(ctrl + f"Filename: {p.as_posix()}\nSize: {len(data)}\nSHA256: {hashlib.sha256(data).hexdigest()}\n")
sys.stdout.write("\n".join(out))
EOF
  chmod +x "$TMP/bin/dpkg-scanpackages"
fi

# Stub rustc with a rustup-like sysroot so preflight does not check Homebrew stdlibs.
cat > "$TMP/bin/rustc" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "--print" ] && [ "${2:-}" = "sysroot" ]; then
  echo "/mock/toolchains/1.101.0"
  exit 0
fi
echo "rustc 1.101.0"
EOF
chmod +x "$TMP/bin/rustc"

export PATH="$TMP/bin:$PATH"
export STUB_LOG="$TMP/dist-build.log"
export CI_KEEP_CACHE=1
export REPO_URL="file://$TMP/remote-apt.git"
export PAGES_URL="https://fhir-rust.github.io/apt"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# 1. --help
out="$("$SCRIPT" --help)"
grep -q '^USAGE:' <<< "$out" || fail "--help missing USAGE:"
echo "ok    --help prints usage"

# 2. Unknown option
if "$SCRIPT" --bogus >/dev/null 2>&1; then
  fail "unknown option unexpectedly succeeded"
fi
echo "ok    unknown option refused"

# 3. Missing GPG key ID
if (cd "$TMP/project" && "$SCRIPT" --pkg-name fhir-cli >/dev/null 2>&1); then
  fail "missing --gpg-key-id unexpectedly succeeded"
fi
echo "ok    missing --gpg-key-id refused"

# 4. Missing secret key exits 69
rc=0
(cd "$TMP/project" && "$SCRIPT" --gpg-key-id DEADBEEF --pkg-name fhir-cli >/dev/null 2>&1) || rc=$?
[ "$rc" -eq 69 ] || fail "missing secret key exited $rc (expected 69)"
echo "ok    missing GPG secret key exits 69"

# 5. Multiple apps without --pkg-name fails clearly
out=""
if out="$(cd "$TMP/project" && "$SCRIPT" --gpg-key-id "$FPR" 2>&1)"; then
  fail "multi-app workspace without --pkg-name unexpectedly succeeded"
fi
grep -q 'Several apps found' <<< "$out" || fail "unexpected multi-app error: $out"
echo "ok    multi-app workspace requires --pkg-name"

# A dist-only root has no Cargo.toml. Never use it as an APT staging area.
if (cd "$TMP/project" && APT_DIR=. "$SCRIPT" --no-push --gpg-key-id "$FPR" --pkg-name fhir-cli >/dev/null 2>&1); then
  fail "accepted project root as APT_DIR"
fi
[ ! -e "$TMP/project/.git" ] || fail "initialized Git in project root"

# 6. Publish fhir-cli -> Package: fhir (infers --tag=fhir-cli-v0.3.1)
mkdir "$TMP/apt"
printf 'unrelated file\n' > "$TMP/apt/unrelated.asc"
(cd "$TMP/project" && APT_DIR="$TMP/apt" "$SCRIPT" --gpg-key-id "$FPR" --pkg-name fhir-cli >/dev/null)
grep -qx 'fhir-cli fhir/Cargo.toml' "$STUB_LOG" || fail "wrong CLI workspace"
cmp "$TMP/apt/fhir.asc" "$TMP/apt/fhir-cli.asc" || fail "stale crate key alias"
if git -C "$TMP/apt" cat-file -e HEAD:unrelated.asc 2>/dev/null; then
  fail "included unrelated .asc file"
fi
if git -C "$TMP/apt" cat-file -e HEAD:fhir-cli_0.3.1_amd64.deb 2>/dev/null; then
  fail "published duplicate package under old crate name"
fi
grep -q -- '--tag=fhir-cli-v0.3.1' "$STUB_LOG" || fail "did not infer --tag=fhir-cli-v0.3.1"
[ -f "$TMP/apt/pool/main/f/fhir/fhir_0.2.0-1_amd64.deb" ] || fail "legacy pool/ .deb not restored"
[ -f "$TMP/apt/.github/workflows/test.yml" ] || fail "legacy workflow not restored"
[ -f "$TMP/apt/fhir_0.3.1_amd64.deb" ] || fail "fhir amd64 .deb missing"
[ -f "$TMP/apt/fhir_0.3.1_arm64.deb" ] || fail "fhir arm64 .deb missing"
grep -q 'Suites: ./' "$TMP/apt/README.md" || fail "README missing DEB822 Suites: ./"
grep -q 'sudo apt install fhir$' "$TMP/apt/README.md" || fail "README missing sudo apt install fhir"
grep -q 'HL7®, and FHIR® are the registered trademarks' "$TMP/apt/README.md" || fail "README missing trademark disclaimer"
gpg --batch --verify "$TMP/apt/InRelease" >/dev/null 2>&1 || fail "root InRelease verification failed"
gpg --batch --verify "$TMP/apt/Release.gpg" "$TMP/apt/Release" >/dev/null 2>&1 || fail "root Release.gpg verification failed"
gpg --batch --verify "$TMP/apt/dists/stable/InRelease" >/dev/null 2>&1 || fail "dists/stable/InRelease verification failed"
gpg --batch --verify "$TMP/apt/dists/stable/Release.gpg" "$TMP/apt/dists/stable/Release" >/dev/null 2>&1 || fail "dists/stable/Release.gpg verification failed"
[ "$(git -C "$TMP/apt" log -1 --format=%G?)" = "G" ] || fail "commit was not GPG-signed"
echo "ok    fhir-cli built, restored legacy .deb, indexed root+stable, signed, and pushed"

# 7. Second pass: publish fhir-axum -> Package: fhir-axum into the same repo
rm -rf "$TMP/apt2"
(cd "$TMP/project" && APT_DIR="$TMP/apt2" "$SCRIPT" --gpg-key-id "$FPR" --pkg-name fhir-axum >/dev/null)
grep -qx 'fhir-axum fhir-axum/Cargo.toml' "$STUB_LOG" || fail "wrong server workspace"
grep -q -- '--tag=fhir-axum-v0.7.2' "$STUB_LOG" || fail "did not infer --tag=fhir-axum-v0.7.2"
[ -f "$TMP/apt2/fhir-axum.asc" ] || fail "fhir-axum.asc missing"
[ -f "$TMP/apt2/fhir.asc" ] || fail "fhir.asc missing after publishing fhir-axum"
grep -q 'sudo apt install fhir-axum$' "$TMP/apt2/README.md" || fail "README missing sudo apt install fhir-axum"
for idx in "$TMP/apt2/Packages" "$TMP/apt2/dists/stable/main/binary-amd64/Packages"; do
  grep -q '^Package: fhir$' "$idx" || fail "$idx missing Package: fhir"
  grep -q '^Version: 0.2.0-1$' "$idx" || fail "$idx missing legacy fhir 0.2.0-1"
  grep -q '^Version: 0.3.1-1$' "$idx" || fail "$idx missing fhir 0.3.1-1"
  grep -q '^Package: fhir-axum$' "$idx" || fail "$idx missing Package: fhir-axum"
  grep -q '^Version: 0.7.2-1$' "$idx" || fail "$idx missing fhir-axum 0.7.2-1"
done
gpg --batch --verify "$TMP/apt2/InRelease" >/dev/null 2>&1 || fail "pass 2 root InRelease failed"
gpg --batch --verify "$TMP/apt2/dists/stable/InRelease" >/dev/null 2>&1 || fail "pass 2 dists/stable/InRelease failed"
echo "ok    fhir-axum coexists with legacy and current fhir across root and dists/stable"

# 8. --no-push commits locally without advancing origin/main
before_remote="$(git -C "$TMP/remote-apt.git" rev-parse main)"
(cd "$TMP/project" && APT_DIR="$TMP/apt3" "$SCRIPT" --no-push --gpg-key-id "$FPR" --pkg-name fhir-cli >/dev/null)
after_remote="$(git -C "$TMP/remote-apt.git" rev-parse main)"
[ "$before_remote" = "$after_remote" ] || fail "--no-push unexpectedly pushed to origin/main"
echo "ok    --no-push commits locally without pushing"
