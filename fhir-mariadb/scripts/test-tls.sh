#!/usr/bin/env bash
# T32, T72, O10.7. Use an isolated cluster with a new private CA and a
# random loopback port, even if the ordinary local fixture is running.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "$#" -gt 1 ] || { [ "$#" -eq 1 ] && [ "$1" != --release ]; }; then
  echo "usage: scripts/test-tls.sh [--release]" >&2
  exit 64
fi
scripts/db.sh build
tmp="$(mktemp -d)"
name="fhir-mariadb-tls-${tmp##*.}"
container=""
cleanup() {
  if [ -n "$container" ]; then
    podman rm -fv "$container" >/dev/null
  fi
  podman secret rm --ignore "$name" >/dev/null
  rm -rf "$tmp"
}
trap cleanup EXIT

umask 077
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=MariaDB test CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign' \
  -keyout "$tmp/ca.key" -out "$tmp/ca.pem"
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
  -keyout "$tmp/server.key" -out "$tmp/server.csr"
cat > "$tmp/extensions" <<'EOF'
basicConstraints=critical,CA:FALSE
subjectAltName=IP:127.0.0.1,DNS:localhost
extendedKeyUsage=serverAuth
EOF
openssl x509 -req -days 1 -in "$tmp/server.csr" -extfile "$tmp/extensions" \
  -CA "$tmp/ca.pem" -CAkey "$tmp/ca.key" -CAcreateserial -out "$tmp/server.pem"
# Only the server's private key and its certificate enter the container.
cat "$tmp/server.key" "$tmp/server.pem" | podman secret create "$name" - >/dev/null
container="$(podman run -d --pull=never --read-only --cap-drop=ALL \
  --security-opt=no-new-privileges --tmpfs /tmp:rw,nosuid,nodev,mode=1777 \
  -v /var/lib/mysql -p 127.0.0.1::3306 -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1 \
  --secret "$name,uid=998,gid=998,mode=0600" localhost/fhir-rust/mariadb-test:11.4 \
  --require-secure-transport=ON --ssl-key="/run/secrets/$name" --ssl-cert="/run/secrets/$name")"

query() {
  podman exec "$container" mariadb --protocol=TCP -h 127.0.0.1 -u root -N -B "$@" -e 'SELECT @@require_secure_transport'
}
for _ in {1..90}; do
  if [ "$(query --ssl --skip-ssl-verify-server-cert 2>/dev/null)" = 1 ]; then break; fi
  sleep 1
done
if [ "$(query --ssl --skip-ssl-verify-server-cert)" != 1 ]; then
  podman logs --tail 30 "$container" >&2
  exit 1
fi
if query --skip-ssl >"$tmp/plain.log" 2>&1; then
  echo 'MariaDB accepted plaintext TCP' >&2
  exit 1
fi
grep -Eq 'ERROR (1045|3159|4151) ' "$tmp/plain.log" || { cat "$tmp/plain.log" >&2; exit 1; }
echo 'MariaDB refused plaintext TCP'

# Leave the mode unset so the store must use its verifying default.
unset FHIR_MARIADB_SSL_MODE
export FHIR_MARIADB_SSL_CA="$tmp/ca.pem" FHIR_MARIADB_REQUIRE_DB=1
address="$(podman port "$container" 3306/tcp)"
export FHIR_MARIADB_TEST_DSN="mysql://root@$address"
test_name=mariadb_store::put_then_get_round_trips_a_resource
cargo test --locked "$@" -p fhir-mariadb-store --test main -- \
  --exact "$test_name" --nocapture --color never 2>&1 | tee "$tmp/store.log"
grep -Fxq "test $test_name ... ok" "$tmp/store.log"
if grep -qi 'skipping:' "$tmp/store.log"; then exit 1; fi
