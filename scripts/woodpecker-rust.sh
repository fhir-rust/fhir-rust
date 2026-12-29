#!/usr/bin/env bash
# Source from a Woodpecker Fedora step at the monorepo root. Each step gets
# a fresh filesystem, but the pipeline shares its checkout and target/.
set -eu
case "${1:-}" in
  fhir-postgresql|fhir-sqlite|fhir-mysql|fhir-mariadb|fhir-mssql|fhir-oracle) ;;
  *) echo "expected a database workspace" >&2; exit 64 ;;
esac

# Use the same verified rustup installer as the container builder.
builder_arg() {
  sed -n "s/^ARG $1=//p" Containerfile
}
case "$(uname -m)" in
  x86_64) rustup_sha="$(builder_arg RUSTUP_SHA256_X86_64)" ;;
  aarch64) rustup_sha="$(builder_arg RUSTUP_SHA256_AARCH64)" ;;
  *) echo "unsupported Woodpecker architecture" >&2; exit 1 ;;
esac
rustup_version="$(builder_arg RUSTUP_VERSION)"
rust_version="$(builder_arg RUST_VERSION)"
test -n "$rust_version"
grep -Fxq "channel = \"$rust_version\"" rust-toolchain.toml
export RUSTUP_TOOLCHAIN="$rust_version"
export RUSTUP_HOME="$PWD/target/woodpecker-rustup"
export CARGO_HOME="$PWD/target/woodpecker-cargo"
export PATH="$CARGO_HOME/bin:$PATH"
export CARGO_TERM_COLOR=always

dnf install -y --setopt=install_weak_deps=False \
  gcc gcc-c++ git-core make cmake perl-interpreter openssl-devel \
  pkgconf-pkg-config python3 diffutils
if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
  installer="$(mktemp -d)/rustup-init"
  curl -fsSL --retry 3 \
    "https://static.rust-lang.org/rustup/archive/$rustup_version/$(uname -m)-unknown-linux-gnu/rustup-init" \
    -o "$installer"
  echo "$rustup_sha  $installer" | sha256sum -c -
  chmod +x "$installer"
  "$installer" -y --no-modify-path --profile minimal --default-toolchain "$rust_version"
fi
cd "$1"
rustc --version
cargo --version
