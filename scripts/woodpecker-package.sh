#!/usr/bin/env bash
# Run in one database workspace. A port ships three libraries (C0.17, C0.18).
set -euo pipefail
port="${PWD##*/}"
version="$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])')"
if [ "${CI_COMMIT_TAG:-}" != "$port-v$version" ]; then
  echo "expected the tag $port-v$version for this workspace" >&2
  exit 1
fi

# Cargo 1.101's temporary registry can report "no hash listed" for a
# sibling package. Build the three extracted archives together with the
# locked workspace dependencies before staging anything for upload.
verify="$(mktemp -d)"
trap 'rm -rf "$verify"' EXIT
# Archive entries have normalized timestamps. A previous build of the same
# version can look fresh to Cargo even when the extracted sources changed.
export CARGO_TARGET_DIR="$verify/target"
export CARGO_BUILD_BUILD_DIR="$verify/target"
cargo package --workspace --locked --no-verify
cp Cargo.lock "$verify/"
ln -s "$PWD/../fhir-store" "$verify/fhir-store"
cat >"$verify/Cargo.toml" <<EOF
[workspace]
resolver = "3"
members = ["map", "gen", "store"]

[patch.crates-io]
$port-map = { path = "map" }
$port-gen = { path = "gen" }
fhir-store = { path = "fhir-store" }
EOF
for component in map gen store; do
  mkdir "$verify/$component"
  tar -xzf "$CARGO_TARGET_DIR/package/$port-$component-$version.crate" \
    -C "$verify/$component" --strip-components=1
done
cargo build --manifest-path "$verify/Cargo.toml" --workspace --locked

mkdir -p ../dist
for component in map gen store; do
  file="$port-$component-$version.crate"
  cp "$CARGO_TARGET_DIR/package/$file" ../dist/
  (cd ../dist && sha256sum "$file" > "$file.sha256")
done
