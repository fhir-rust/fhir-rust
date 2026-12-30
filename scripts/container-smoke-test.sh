#!/usr/bin/env bash
# Smoke-test the built fhir-axum OCI image under full runtime restrictions
# (spec/containerization-with-podman/):
#   - Rootless Podman, non-root UID:GID 65532:65532
#   - Read-only root filesystem, --cap-drop=ALL, no-new-privileges
#   - Loopback port bindings only (127.0.0.1)
#   - Secrets mounted via Podman secrets (*_FILE), verified absent from env/logs
#   - Startup, /health, /ready, /metrics, 401 enforcement, CRUD + search
#   - Graceful SIGTERM shutdown (exit code 0)
#   - Persistent volume survival across container restart
#   - DNS + TLS verification inside the FROM scratch runtime
#
# Zero Cargo/Rust dependency: uses only Podman, Python 3 stdlib, and OpenSSL.
#
# Options:
#   --image REF          Image reference to test (default: localhost/fhir-rust/fhir-axum:dev)
#   --oci-archive PATH   Load OCI archive into Podman first before running
#   --no-pull            Require cached fixtures (default). Never pull the application.
#   --pull-fixtures      Allow a pull of the locked TLS helper or Oracle Free
#   --oracle             Exercise the Oracle image with a disposable R5 database
#   --skip-dns-tls       Skip the DNS/TLS check (for a standalone archive)
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"

IMAGE_REF="localhost/fhir-rust/fhir-axum:dev"
OCI_ARCHIVE=""
SKIP_DNS_TLS=0
ENGINE=sqlite
PULL=never

while [ $# -gt 0 ]; do
  case "$1" in
    --image) shift; IMAGE_REF="$1" ;;
    --oci-archive) shift; OCI_ARCHIVE="$1" ;;
    --no-pull) PULL=never ;;
    --pull-fixtures) PULL=missing ;;
    --oracle) ENGINE=oracle ;;
    --skip-dns-tls) SKIP_DNS_TLS=1 ;;
    -h|--help)
      sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "error: unknown option '$1'" >&2
      exit 64
      ;;
  esac
  shift
done

for tool in podman python3 openssl; do
  command -v "$tool" >/dev/null 2>&1 || { echo "error: '$tool' is required" >&2; exit 1; }
done

if [ -n "$OCI_ARCHIVE" ]; then
  echo "loading OCI archive: $OCI_ARCHIVE"
  LOADED_REF="$(podman load -i "$OCI_ARCHIVE" | awk '/Loaded image/{print $NF}' | tail -1)"
  if [ -n "$LOADED_REF" ]; then
    IMAGE_REF="$LOADED_REF"
  fi
fi

# Never search the host image cache by executing unrelated images.
fixture() {
  local ref
  ref="$(awk -F ' *\\| *' -v key="$1" '$1 == key {print $2 ":" $3 "@" $4}' containers/images.lock)"
  [[ "$ref" =~ @sha256:[a-f0-9]{64}$ ]] || exit 1
  # `podman pull --policy` needs a newer Podman than GitHub's Ubuntu runners have.
  if ! podman image exists "$ref"; then
    [ "$PULL" = missing ] || { echo "error: fixture image is not present: $ref" >&2; exit 1; }
    podman pull --quiet --platform "linux/$(podman info --format '{{.Host.Arch}}')" "$ref" >/dev/null
  fi
  echo "$ref"
}

SUFFIX="$$-$(date +%s)"
VOL_NAME="fhir-smoke-data-${SUFFIX}"
NET_NAME="fhir-smoke-net-${SUFFIX}"
CTR_1="fhir-smoke-app1-${SUFFIX}"
CTR_2="fhir-smoke-app2-${SUFFIX}"
TLS_CTR="fhir-smoke-tls-${SUFFIX}"
SEC_PASETO="fhir-smoke-paseto-${SUFFIX}"
SEC_CHAIN="fhir-smoke-chain-${SUFFIX}"
ORACLE_DB="fhir-smoke-oracle-${SUFFIX}"
SEC_PASSWORD="fhir-smoke-password-${SUFFIX}"
SEC_ADMIN="fhir-smoke-admin-${SUFFIX}"
mkdir -p "$ROOT/target/containers"
WORK="$(mktemp -d "$ROOT/target/containers/smoke-work.XXXXXX")"
VOL_RELABEL=",Z"
[ "$(uname -s)" = "Darwin" ] && VOL_RELABEL=""

cleanup() {
  for c in "$CTR_1" "$CTR_2" "$TLS_CTR"; do
    podman rm -f "$c" >/dev/null 2>&1 || true
  done
  if [ "$ENGINE" = oracle ]; then
    podman rm -fv "$ORACLE_DB" >/dev/null 2>&1 || true
    podman secret rm "$SEC_PASSWORD" "$SEC_ADMIN" >/dev/null 2>&1 || true
  else
    podman volume rm -f "$VOL_NAME" >/dev/null 2>&1 || true
  fi
  podman network rm -f "$NET_NAME" >/dev/null 2>&1 || true
  podman secret rm "$SEC_PASETO" >/dev/null 2>&1 || true
  podman secret rm "$SEC_CHAIN" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

# Generate throwaway Ed25519 keypair + PASETO v4.public token + HMAC chain key
# using only OpenSSL 3.x and Python 3 stdlib (no Cargo required on target host).
openssl genpkey -algorithm ED25519 -out "$WORK/issuer.pem" >/dev/null 2>&1
openssl pkey -in "$WORK/issuer.pem" -pubout -outform DER -out "$WORK/issuer-pub.der" >/dev/null 2>&1

PASETO_PUB_HEX="$(python3 - "$WORK/issuer-pub.der" <<'PY'
import sys
der = open(sys.argv[1], "rb").read()
# Ed25519 SubjectPublicKeyInfo DER ends with the raw 32-byte public key.
print(der[-32:].hex())
PY
)"
CHAIN_KEY_HEX="$(openssl rand -hex 32)"

TOKEN="$(python3 - "$WORK/issuer.pem" "$WORK" <<'PY'
import base64, json, os, struct, subprocess, sys

priv_pem, work = sys.argv[1], sys.argv[2]
header = b"v4.public."
payload = json.dumps({
    "sub": "container-smoke@local.example",
    "iat": "2026-01-01T00:00:00Z",
    "nbf": "2026-01-01T00:00:00Z",
    "exp": "2099-01-01T00:00:00Z",
}, separators=(",", ":")).encode("utf-8")
footer = b""
implicit = b""

# PASETO v4 PAE encoding
parts = [header, payload, footer, implicit]
pae = struct.pack("<Q", len(parts))
for p in parts:
    pae += struct.pack("<Q", len(p)) + p

pae_path = os.path.join(work, "pae.bin")
sig_path = os.path.join(work, "sig.bin")
with open(pae_path, "wb") as f:
    f.write(pae)

subprocess.check_call(
    ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", priv_pem, "-in", pae_path, "-out", sig_path],
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
)
sig = open(sig_path, "rb").read()
assert len(sig) == 64, f"expected 64-byte Ed25519 signature, got {len(sig)}"
token = "v4.public." + base64.urlsafe_b64encode(payload + sig).rstrip(b"=").decode("ascii")
print(token)
PY
)"

printf '%s\n' "$PASETO_PUB_HEX" > "$WORK/paseto.pub"
printf '%s\n' "$CHAIN_KEY_HEX" > "$WORK/chain.key"
chmod 0600 "$WORK/paseto.pub" "$WORK/chain.key"

podman secret create "$SEC_PASETO" "$WORK/paseto.pub" >/dev/null
podman secret create "$SEC_CHAIN" "$WORK/chain.key" >/dev/null

# Pick free loopback host ports.
PORTS="$(python3 - <<'PY'
import socket
s1 = socket.socket(); s1.bind(("127.0.0.1", 0))
s2 = socket.socket(); s2.bind(("127.0.0.1", 0))
print(s1.getsockname()[1], s2.getsockname()[1])
s1.close(); s2.close()
PY
)"
FHIR_PORT="${PORTS%% *}"
ADMIN_PORT="${PORTS#* }"

RUN_RESTRICTED=(
  --pull=never
  --user 65532:65532
  --read-only
  --cap-drop=ALL
  --security-opt=no-new-privileges:true
  --tmpfs "/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777"
  --tmpfs "/var/lib/fhir-axum/exports:rw,noexec,nosuid,nodev,size=64m,mode=1777"
  --pids-limit=128
  --memory=512m
  --cpus=2
  --secret "${SEC_PASETO},type=mount,uid=65532,gid=65532,mode=0400"
  --secret "${SEC_CHAIN},type=mount,uid=65532,gid=65532,mode=0400"
)

if [ "$ENGINE" = oracle ]; then
  db_image="$(fixture oracle-test)"
  # No published database port. The isolated test network uses plaintext.
  podman network create --internal "$NET_NAME" >/dev/null
  openssl rand -hex 14 | podman secret create "$SEC_ADMIN" - >/dev/null
  password="$(openssl rand -hex 14)"
  printf '%s\n' "$password" | podman secret create "$SEC_PASSWORD" - >/dev/null
  podman run -d --name "$ORACLE_DB" --pull=never --network "$NET_NAME" --network-alias db \
    --secret "$SEC_ADMIN,uid=54321,mode=0400" -e "ORACLE_PASSWORD_FILE=/run/secrets/$SEC_ADMIN" \
    "$db_image" >/dev/null
  for _ in {1..180}; do
    if [ "$(podman inspect --format '{{.State.Running}}' "$ORACLE_DB")" != true ]; then
      echo "Oracle Free exited during startup" >&2
      exit 1
    fi
    if podman exec "$ORACLE_DB" healthcheck.sh >/dev/null 2>&1; then break; fi
    sleep 2
  done
  podman exec "$ORACLE_DB" healthcheck.sh
  if ! podman exec -i "$ORACLE_DB" sqlplus -s / as sysdba >/dev/null <<SQL
WHENEVER SQLERROR EXIT FAILURE
ALTER SESSION SET CONTAINER = FREEPDB1;
CREATE USER R5 IDENTIFIED BY "$password";
GRANT CREATE SESSION, CREATE TABLE, CREATE TRIGGER, CREATE PROCEDURE, CREATE SEQUENCE, UNLIMITED TABLESPACE TO R5;
SQL
  then
    echo "Unable to provision the disposable Oracle R5 user" >&2
    exit 1
  fi
  RUN_RESTRICTED+=(--network "$NET_NAME"
    --secret "$SEC_PASSWORD,uid=65532,gid=65532,mode=0400"
    -e FHIR_AXUM_ORACLE_CONNECT=db:1521/FREEPDB1
    -e "FHIR_AXUM_ORACLE_R5_PASSWORD_FILE=/run/secrets/$SEC_PASSWORD")
  chain=FHIR_ORACLE
else
  podman volume create "$VOL_NAME" >/dev/null
  RUN_RESTRICTED+=(-v "${VOL_NAME}:/var/lib/fhir-axum/data"
    -e FHIR_AXUM_DB=/var/lib/fhir-axum/data/fhir.sqlite)
  chain=FHIR_SQLITE
fi

echo "1/6 initializing R5 $ENGINE schema via fhir_axum-init..."
initialize() {
  podman run --rm "${RUN_RESTRICTED[@]}" --entrypoint /usr/local/bin/fhir_axum-init "$IMAGE_REF" r5
}
initialize
INIT_2="$(initialize)"
grep -q "already initialized $ENGINE r5" <<< "$INIT_2" || {
  echo "FAIL: second fhir_axum-init was not idempotent: $INIT_2" >&2
  exit 1
}

start_server() {
  local name="$1"
  podman run -d --name "$name" \
    "${RUN_RESTRICTED[@]}" \
    -p "127.0.0.1:${FHIR_PORT}:5150" \
    -p "127.0.0.1:${ADMIN_PORT}:9100" \
    -e BINDING=0.0.0.0 \
    -e FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true \
    -e FHIR_AXUM_ADMIN_BIND=0.0.0.0:9100 \
    -e "FHIR_AXUM_PASETO_PUBLIC_KEY_FILE=/run/secrets/${SEC_PASETO}" \
    -e "${chain}_CHAIN_KEY_FILE=/run/secrets/${SEC_CHAIN}" \
    -e "${chain}_CHAIN_KEY_ID=smoke-k1" \
    "$IMAGE_REF" start >/dev/null
}

wait_ready() {
  python3 - "$ADMIN_PORT" <<'PY'
import sys, time, urllib.request
url = f"http://127.0.0.1:{sys.argv[1]}/ready"
deadline = time.time() + 60
while time.time() < deadline:
    try:
        with urllib.request.urlopen(url, timeout=2) as resp:
            if resp.status == 200:
                sys.exit(0)
    except Exception:
        pass
    time.sleep(0.5)
sys.exit("timeout waiting for /ready")
PY
}

echo "2/6 starting restricted container (user 65532:65532, read-only, cap-drop=ALL, no-new-privileges)..."
start_server "$CTR_1"
wait_ready || { podman logs "$CTR_1" >&2 || true; exit 1; }

# Ensure secret material never appears in container env or logs.
ENV_DUMP="$(podman inspect --format '{{range .Config.Env}}{{println .}}{{end}}' "$CTR_1")"
if grep -qF "$CHAIN_KEY_HEX" <<< "$ENV_DUMP"; then
  echo "FAIL: chain key leaked into container environment" >&2
  exit 1
fi
LOG_DUMP="$(podman logs "$CTR_1" 2>&1)"
if grep -qF "$CHAIN_KEY_HEX" <<< "$LOG_DUMP"; then
  echo "FAIL: chain key leaked into container logs" >&2
  exit 1
fi

if [ "$ENGINE" = oracle ]; then
  if grep -qF "$password" <<< "$ENV_DUMP$LOG_DUMP"; then
    echo "FAIL: Oracle password appeared in environment or logs" >&2
    exit 1
  fi
  grep -qF 'M14.22' <<< "$LOG_DUMP" || { echo "FAIL: missing Oracle transport warning" >&2; exit 1; }
fi

echo "3/6 checking /health, /ready, /metrics, 401 enforcement, CRUD, and search..."
PATIENT_ID="$(python3 - "$FHIR_PORT" "$ADMIN_PORT" "$TOKEN" <<'PY'
import json, sys, urllib.error, urllib.request

fhir_port, admin_port, token = sys.argv[1], sys.argv[2], sys.argv[3]
fhir = f"http://127.0.0.1:{fhir_port}"
admin = f"http://127.0.0.1:{admin_port}"

def get(url, headers=None):
    req = urllib.request.Request(url, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status, r.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8")

st, body = get(f"{admin}/health")
assert st == 200 and body == "ok\n", (st, body)
st, body = get(f"{admin}/ready")
assert st == 200 and body == "ready\n", (st, body)
st, body = get(f"{admin}/metrics")
assert st == 200 and "fhir_axum_http_request_duration_seconds" in body, (st, body[:200])

# Unauthenticated FHIR request must return 401 OperationOutcome.
st, body = get(f"{fhir}/r5/metadata")
assert st == 401 and "OperationOutcome" in body, (st, body)

auth = {"Authorization": f"Bearer {token}", "Content-Type": "application/fhir+json"}

# Create Patient.
patient = {
    "resourceType": "Patient",
    "name": [{"family": "SmokeTest", "given": ["Podman"]}],
    "birthDate": "1980-05",
}
req = urllib.request.Request(
    f"{fhir}/r5/Patient",
    data=json.dumps(patient).encode("utf-8"),
    headers=auth,
    method="POST",
)
try:
    with urllib.request.urlopen(req, timeout=10) as r:
        assert r.status == 201, r.status
        created = json.loads(r.read().decode("utf-8"))
except urllib.error.HTTPError as e:
    raise AssertionError(f"POST /r5/Patient failed: {e.code} {e.read().decode('utf-8')}") from e
pid = created["id"]
assert created["birthDate"] == "1980-05", created

# Read back.
st, body = get(f"{fhir}/r5/Patient/{pid}", auth)
assert st == 200 and json.loads(body)["id"] == pid, (st, body)

# Search.
st, body = get(f"{fhir}/r5/Patient?family=SmokeTest", auth)
bundle = json.loads(body)
assert st == 200 and bundle["type"] == "searchset" and any(e["resource"]["id"] == pid for e in bundle.get("entry", [])), (st, body)

print(pid)
PY
)"
echo "created Patient/$PATIENT_ID"

echo "4/6 checking graceful SIGTERM shutdown..."
podman stop --time 15 "$CTR_1" >/dev/null
EXIT_CODE="$(podman inspect --format '{{.State.ExitCode}}' "$CTR_1")"
if [ "$EXIT_CODE" != "0" ]; then
  echo "FAIL: expected graceful shutdown exit code 0, got $EXIT_CODE" >&2
  podman logs "$CTR_1" >&2 || true
  exit 1
fi
podman rm "$CTR_1" >/dev/null

echo "5/6 checking persistent storage across container restart..."
start_server "$CTR_2"
wait_ready || { podman logs "$CTR_2" >&2 || true; exit 1; }
python3 - "$FHIR_PORT" "$TOKEN" "$PATIENT_ID" <<'PY'
import json, sys, urllib.request
fhir = f"http://127.0.0.1:{sys.argv[1]}"
auth = {"Authorization": f"Bearer {sys.argv[2]}"}
pid = sys.argv[3]

req = urllib.request.Request(f"{fhir}/r5/Patient/{pid}", headers=auth)
with urllib.request.urlopen(req, timeout=10) as r:
    assert r.status == 200
    body = json.loads(r.read().decode("utf-8"))
    assert body["id"] == pid and body["birthDate"] == "1980-05"

req = urllib.request.Request(f"{fhir}/r5/Patient/{pid}/_history", headers=auth)
with urllib.request.urlopen(req, timeout=10) as r:
    assert r.status == 200
    hist = json.loads(r.read().decode("utf-8"))
    assert hist["type"] == "history" and len(hist.get("entry", [])) >= 1
PY
podman stop --time 15 "$CTR_2" >/dev/null
podman rm "$CTR_2" >/dev/null

if [ "$ENGINE" = oracle ]; then
  echo "6/6 Oracle used private DNS. Oracle transport TLS was not exercised."
elif [ "$SKIP_DNS_TLS" -eq 0 ]; then
    echo "6/6 checking DNS resolution and TLS verification inside FROM scratch runtime..."
    # AlmaLinux 9 includes Python with OpenSSL. Mount only the TLS fixture.
    helper="$(fixture mariadb-test)"
    mkdir "$WORK/certs"
    certs="$WORK/certs"
    podman network create "$NET_NAME" >/dev/null
    cat > "$WORK/leaf.ext" <<'EXT'
basicConstraints=CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:tls-db
EXT
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
      -days 1 -keyout "$WORK/ca.key" -out "$WORK/ca.crt" \
      -subj "/CN=fhir-smoke-ca" \
      -addext "basicConstraints=critical,CA:TRUE" \
      -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
      -keyout "$certs/tls.key" -out "$WORK/tls.csr" \
      -subj "/CN=tls-db" >/dev/null 2>&1
    openssl x509 -req -in "$WORK/tls.csr" -CA "$WORK/ca.crt" -CAkey "$WORK/ca.key" \
      -CAcreateserial -days 1 -out "$certs/tls.crt" -extfile "$WORK/leaf.ext" >/dev/null 2>&1
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
      -days 1 -keyout "$WORK/wrong.key" -out "$WORK/wrong.crt" \
      -subj "/CN=wrong-ca" \
      -addext "basicConstraints=critical,CA:TRUE" \
      -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
    chmod 0644 "$WORK/ca.crt" "$certs/tls.crt" "$WORK/wrong.crt" "$certs/tls.key"

    # Minimal PostgreSQL SSLRequest ('S') -> TLS handshake server in Python.
    cat > "$certs/pg_tls_probe.py" <<'PY'
import socket, ssl, struct
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.minimum_version = ssl.TLSVersion.TLSv1_3
ctx.load_cert_chain("/certs/tls.crt", "/certs/tls.key")
srv = socket.socket()
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("0.0.0.0", 5432))
srv.listen(8)
print("tls-probe listening", flush=True)
while True:
    conn, _ = srv.accept()
    try:
        req = conn.recv(8)
        if len(req) == 8 and struct.unpack("!II", req) == (8, 80877103):
            conn.sendall(b"S")
            tls_conn = ctx.wrap_socket(conn, server_side=True)
            print("TLS_HANDSHAKE_OK", flush=True)
            _startup = tls_conn.recv(1024)
            msg = b"SFATAL\x00VFATAL\x00C28P01\x00Mtls-handshake-ok\x00\x00"
            tls_conn.sendall(b"E" + struct.pack("!I", len(msg) + 4) + msg)
            tls_conn.close()
        else:
            conn.close()
    except Exception as exc:
        print(f"probe err: {exc}", flush=True)
        try:
            conn.close()
        except Exception:
            pass
PY
    podman run -d --name "$TLS_CTR" \
      --pull=never \
      --network "$NET_NAME" \
      --network-alias tls-db \
      --read-only --cap-drop=ALL --security-opt=no-new-privileges --user 65532:65532 \
      -v "$certs:/certs:ro${VOL_RELABEL}" \
      "$helper" python3 /certs/pg_tls_probe.py >/dev/null
    sleep 1

    # Trusted CA must complete DNS + TLS handshake (deadpool formats the
    # resulting PostgreSQL ErrorResponse as bare "db error", so verify the
    # handshake on the probe server log directly).
    TRUSTED_OUT="$(podman run --rm \
      --pull=never --user 65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true \
      --network "$NET_NAME" \
      -v "$WORK/ca.crt:/certs/ca.crt:ro${VOL_RELABEL}" \
      -e FHIR_AXUM_BACKEND=postgresql \
      -e "FHIR_AXUM_PG_DSN=host=tls-db port=5432 user=fhir password=probe dbname=fhir" \
      -e PGSSLMODE=verify-full \
      -e PGSSLROOTCERT=/certs/ca.crt \
      --entrypoint /usr/local/bin/fhir_axum-init \
      "$IMAGE_REF" r5 2>&1 || true)"
    OK_COUNT="$(podman logs "$TLS_CTR" 2>&1 | grep -c '^TLS_HANDSHAKE_OK$' || true)"
    if [ "$OK_COUNT" -ne 1 ] || grep -q "error performing TLS handshake" <<< "$TRUSTED_OUT"; then
      echo "FAIL: DNS+TLS check with trusted CA did not complete handshake (ok_count=$OK_COUNT): $TRUSTED_OUT" >&2
      podman logs "$TLS_CTR" >&2 || true
      exit 1
    fi

    # Untrusted CA must fail TLS certificate verification (never silently downgrade).
    UNTRUSTED_OUT="$(podman run --rm \
      --pull=never --user 65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true \
      --network "$NET_NAME" \
      -v "$WORK/wrong.crt:/certs/ca.crt:ro${VOL_RELABEL}" \
      -e FHIR_AXUM_BACKEND=postgresql \
      -e "FHIR_AXUM_PG_DSN=host=tls-db port=5432 user=fhir password=probe dbname=fhir" \
      -e PGSSLMODE=verify-full \
      -e PGSSLROOTCERT=/certs/ca.crt \
      --entrypoint /usr/local/bin/fhir_axum-init \
      "$IMAGE_REF" r5 2>&1 || true)"
    OK_COUNT="$(podman logs "$TLS_CTR" 2>&1 | grep -c '^TLS_HANDSHAKE_OK$' || true)"
    if [ "$OK_COUNT" -ne 1 ] || ! grep -q "error performing TLS handshake" <<< "$UNTRUSTED_OUT"; then
      echo "FAIL: TLS verification did not reject untrusted CA (ok_count=$OK_COUNT): $UNTRUSTED_OUT" >&2
      podman logs "$TLS_CTR" >&2 || true
      exit 1
    fi

    # With PGSSLROOTCERT unset, SSL_CERT_FILE inside FROM scratch must load the
    # bundled CA store (no "no platform trust anchors") and still reject the
    # untrusted self-signed probe certificate.
    DEFAULT_CA_OUT="$(podman run --rm \
      --pull=never --user 65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true \
      --network "$NET_NAME" \
      -e FHIR_AXUM_BACKEND=postgresql \
      -e "FHIR_AXUM_PG_DSN=host=tls-db port=5432 user=fhir password=probe dbname=fhir" \
      -e PGSSLMODE=verify-full \
      --entrypoint /usr/local/bin/fhir_axum-init \
      "$IMAGE_REF" r5 2>&1 || true)"
    OK_COUNT="$(podman logs "$TLS_CTR" 2>&1 | grep -c '^TLS_HANDSHAKE_OK$' || true)"
    if grep -q "no platform trust anchors" <<< "$DEFAULT_CA_OUT"; then
      echo "FAIL: FROM scratch image did not load bundled CA certificates: $DEFAULT_CA_OUT" >&2
      exit 1
    fi
    if [ "$OK_COUNT" -ne 1 ] || ! grep -q "error performing TLS handshake" <<< "$DEFAULT_CA_OUT"; then
      echo "FAIL: default CA bundle did not reject untrusted certificate (ok_count=$OK_COUNT): $DEFAULT_CA_OUT" >&2
      podman logs "$TLS_CTR" >&2 || true
      exit 1
    fi
    podman rm -f "$TLS_CTR" >/dev/null 2>&1 || true
    echo "DNS + TLS verify-full (positive & negative CA checks) passed inside FROM scratch."
else
  echo "6/6 SKIP: DNS/TLS check skipped (--skip-dns-tls)"
fi

echo "OK: container smoke tests passed for $IMAGE_REF"
