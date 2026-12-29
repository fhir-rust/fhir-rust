#!/usr/bin/env bash
# Exercise archive verification without a registry, database or release service.
set -euo pipefail
package="$(cd "$(dirname "$0")" && pwd)/woodpecker-package.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/fhir-test"
cd "$tmp/fhir-test"
export CARGO_NET_OFFLINE=true CARGO_TERM_COLOR=never
export CARGO_TARGET_DIR="$PWD/target"
export CARGO_BUILD_BUILD_DIR="$PWD/target"
cat > Cargo.toml <<'TOML'
[workspace]
resolver = "3"
members = ["map", "gen", "store"]
[workspace.package]
version = "1.0.0"
[patch.crates-io]
fhir-test-map = { path = "map" }
fhir-test-gen = { path = "gen" }
fhir-store = { path = "../fhir-store" }
TOML
for component in map gen store ../fhir-store; do
  name="fhir-test-$component"
  if [ "$component" = ../fhir-store ]; then name=fhir-store; fi
  mkdir -p "$component/src"
  printf '[package]\nname = "%s"\nversion = "1.0.0"\nedition = "2024"\n' "$name" > "$component/Cargo.toml"
  echo 'pub fn example() {}' > "$component/src/lib.rs"
done
cargo generate-lockfile --quiet
if CI_COMMIT_TAG=fhir-test-v2.0.0 "$package" > ../wrong-tag.log 2>&1; then
  echo "accepted a mismatched release tag" >&2
  exit 1
fi
grep -q 'expected the tag fhir-test-v1.0.0' ../wrong-tag.log
test ! -e ../dist

export CI_COMMIT_TAG=fhir-test-v1.0.0
"$package" > ../good.log 2>&1 || { cat ../good.log >&2; exit 1; }
(cd ../dist && sha256sum --check fhir-test-{map,gen,store}-1.0.0.crate.sha256)
mv ../dist ../good

# Same version, different source. Reusing the prior build directory can
# hide this error because Cargo normalizes mtimes when packaging.
echo 'compile_error!("broken archive");' >> map/src/lib.rs
if "$package" > ../broken.log 2>&1; then
  echo "staged a broken map archive" >&2
  exit 1
fi
grep -q 'error: broken archive' ../broken.log || { cat ../broken.log >&2; exit 1; }
test ! -e ../dist
echo "OK: verified checksums and rejected a wrong tag and a broken archive."
