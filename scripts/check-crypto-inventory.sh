#!/usr/bin/env bash
# Is every cryptographic dependency named in the inventory?
# (doc/post-quantum-cryptography.md)
#
# It reads every Cargo.lock; no Rust toolchain is needed. A lockfile also lists
# optional crates that are never built (`ring` is one), so whether `ring` is
# actually in a build is not decided here: each workspace's deny.toml bans it.
#
# Limit: crates are recognised by name (the list and pattern below).
set -euo pipefail

root="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
inventory="$root/doc/post-quantum-cryptography.md"

known='ring|rand|rand_core|rand_chacha|getrandom|digest|subtle|zeroize|zeroize_derive|ctutils|cmov|keccak|reqwest|mssql|oracle|mysql_async|postgres-protocol|libsqlite3-sys|pasetors|orion|ct-codecs|rsa|age|k256|p256|p384|p521|dsa|ecdsa|blake2|blake3|argon2|bcrypt|scrypt|pbkdf2|hkdf|poly1305|ghash|polyval|quinn|russh|ssh2|jsonwebtoken|oqs|pqcrypto'
pattern='tls|ssl|crypt|webpki|schannel|security-framework|^sha[0-9-]|^md-?5|hmac|^aes|chacha|salsa|ed25519|25519|ml-kem|ml-dsa|slh-dsa|aws-lc|aead|cipher|signature'

[[ -f "$inventory" ]] || { echo "check-crypto-inventory: $inventory is missing" >&2; exit 1; }

locks=0
status=0
while IFS= read -r lock; do
  locks=$((locks + 1))
  rel="${lock#"$root"/}"
  while IFS= read -r crate; do
    if ! grep -qF -- "\`$crate\`" "$inventory"; then
      echo "$rel: \`$crate\` is not named in doc/post-quantum-cryptography.md" >&2
      status=1
    fi
  done < <(sed -n 's/^name = "\(.*\)"$/\1/p' "$lock" |
    grep -v '^fhir' |
    grep -E -- "^($known)$|$pattern" | sort -u || true)
done < <(find "$root" \( -name target -o -name node_modules -o -name .git -o -name fhir-rust.github.io \) -prune -o -name Cargo.lock -print | sort)

# A run that read nothing has checked nothing.
[[ "$locks" -gt 0 ]] || { echo "check-crypto-inventory: no Cargo.lock under $root" >&2; exit 1; }
[[ "$status" -eq 0 ]] && echo "check-crypto-inventory: $locks lockfiles, every cryptographic crate named"
exit "$status"
