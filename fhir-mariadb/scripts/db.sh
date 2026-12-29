#!/usr/bin/env bash
# Local database container for the live test suite.
#
# Most of this project's guarantees are database guarantees, so most of the test
# suite only means anything against a real engine. CI and local runs use the same
# recipe and the same MariaDB release series.
#
#   scripts/db.sh up        build, start the container and wait for TCP
#   scripts/db.sh build     build the local test image only
#   scripts/db.sh test      up, then run the live suite against it
#   scripts/db.sh dsn       print the export line for a manual run
#   scripts/db.sh client    open an interactive client inside the container
#   scripts/db.sh logs      tail the server log
#   scripts/db.sh status    is it running?
#   scripts/db.sh corpus    lay out the FHIR spec/example corpus the tests need
#   scripts/db.sh down      stop and remove it (data is not persisted)
#
# Podman by default, Docker if that is what is installed. The engine caches
# image layers and owns the disposable database volume.
set -euo pipefail

ENGINE="mariadb"
LOCAL_IMAGE=localhost/fhir-rust/mariadb-test:11.4
IMAGE="${FHIR_MARIADB_IMAGE:-$LOCAL_IMAGE}"
BIND="${FHIR_MARIADB_BIND:-127.0.0.1}"
PORT="13307"
ENV_VAR="FHIR_MARIADB_TEST_DSN"
NAME="fhir-mariadb-db"

cd "$(dirname "$0")/.."
REPO="$PWD"

# ---------------------------------------------------------------- container CLI

if command -v podman >/dev/null 2>&1; then
  CT=podman
elif command -v docker >/dev/null 2>&1; then
  CT=docker
else
  echo "error: neither podman nor docker is installed" >&2
  exit 1
fi

ct() { "$CT" "$@"; }

require_runtime() {
  if ! ct info >/dev/null 2>&1; then
    echo "error: $CT is installed but not responding." >&2
    if [ "$CT" = podman ]; then
      echo "hint: podman machine start" >&2
    else
      echo "hint: start Docker Desktop" >&2
    fi
    exit 1
  fi
}

running() { [ -n "$(ct ps -q --filter "name=^${NAME}$" 2>/dev/null)" ]; }
exists()  { [ -n "$(ct ps -aq --filter "name=^${NAME}$" 2>/dev/null)" ]; }

# ------------------------------------------------------------------ per engine

build() {
  local platform
  if [ "$CT" = podman ]; then
    platform="$(ct info --format '{{.Host.Arch}}')"
  else
    platform="$(ct version --format '{{.Server.Arch}}')"
  fi
  ct build --platform "linux/$platform" -f scripts/mariadb/Containerfile -t "$LOCAL_IMAGE" scripts/mariadb
}

RUN_ARGS=(
  -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1
  -p "${BIND}:${PORT}:3306"
)
# Require a real TCP query, including after the initialization SQL runs.
ready() {
  ct exec "$NAME" mariadb --protocol=TCP -h 127.0.0.1 -P 3306 -u root \
    --skip-ssl-verify-server-cert -e "select 1" >/dev/null 2>&1
}
dsn_line() {
  cat <<EOF
export ${ENV_VAR}=mysql://root@127.0.0.1:${PORT}
export FHIR_MARIADB_SSL_MODE=DISABLED   # loopback dev container only; see O10.7 / F-54
EOF
}
client_cmd() { ct exec -it "$NAME" mariadb -u root; }

# ------------------------------------------------------------- spec and corpus
#
# Most live tests need the FHIR definitions (to build a relational map) and the
# published examples (to round-trip). CI downloads them from hl7.org. Locally
# they are usually already on disk in a sibling checkout, so this locates them
# rather than making every developer re-download 5,000 files — and exports an
# override so nobody has to.

SPEC_ENV="${ENV_VAR%_TEST_*}_SPEC_DIR"
CORPUS_ENV="${ENV_VAR%_TEST_*}_CORPUS_DIR"
CORPUS_DIR="$REPO/target/test-corpus"

# Resolve relative overrides before linking the example directories (F-55).
find_spec() {
  local spec="${!SPEC_ENV:-$REPO/../fhir/doc/fhir-specifications}"
  [ -d "$spec" ] && (cd "$spec" && pwd -P)
}

# The tests expect `<corpus>/{stu3,r4,r5}/*.json`, while a spec checkout stores
# examples as `<spec>/{r3,r4,r5}/fhir-examples-json`. Symlinks bridge the two
# without copying tens of thousands of files.
corpus() {
  local spec
  if ! spec="$(find_spec)"; then
    echo "error: no FHIR spec directory found." >&2
    echo "hint: set $SPEC_ENV=/path/to/fhir-specifications" >&2
    exit 1
  fi
  rm -rf "$CORPUS_DIR"
  mkdir -p "$CORPUS_DIR"
  local made=0
  for pair in "stu3:r3" "r4:r4" "r5:r5"; do
    local want="${pair%%:*}" have="${pair##*:}"
    local src="$spec/$have/fhir-examples-json"
    if [ -d "$src" ]; then
      ln -s "$src" "$CORPUS_DIR/$want"
      local examples=("$src"/*.json)
      [ -f "${examples[0]:-}" ] || examples=()
      printf '  %-5s -> %s (%s files)\n' "$want" "$src" "${#examples[@]}"
      made=$((made+1))
    fi
  done
  [ "$made" -gt 0 ] || { echo "error: no example directories under $spec" >&2; exit 1; }
  echo "spec:   $spec"
  echo "corpus: $CORPUS_DIR"
}

# Appended to `dsn` when the inputs can be located, so one eval sets everything.
spec_exports() {
  local spec
  if spec="$(find_spec)"; then
    printf 'export %s=%q\n' "$SPEC_ENV" "$spec"
    [ -d "$CORPUS_DIR" ] && printf 'export %s=%q\n' "$CORPUS_ENV" "$CORPUS_DIR"
  fi
  return 0
}

# ---------------------------------------------------------------------- actions

wait_ready() {
  printf 'waiting for %s' "$ENGINE"
  for _ in $(seq 1 120); do
    if ready; then
      echo ' ready'
      return 0
    fi
    printf '.'
    sleep 1
  done
  echo ' timed out' >&2
  echo '--- last 30 log lines ---' >&2
  ct logs --tail 30 "$NAME" >&2 || true
  exit 1
}

up() {
  require_runtime
  if running; then
    echo "$NAME already running"
  else
    exists && ct rm -fv "$NAME" >/dev/null
    if [ -z "${FHIR_MARIADB_IMAGE:-}" ]; then
      build
      RUN_ARGS+=(--read-only --cap-drop=ALL --security-opt=no-new-privileges
        --tmpfs "/tmp:rw,nosuid,nodev,mode=1777" -v /var/lib/mysql)
    fi
    echo "starting $NAME from $IMAGE"
    ct run -d --name "$NAME" "${RUN_ARGS[@]}" "$IMAGE" >/dev/null
  fi
  wait_ready
  echo
  echo "to use it in this shell:"
  dsn_line
  spec_exports
}

down() {
  require_runtime
  if exists; then
    if running; then ct stop "$NAME" >/dev/null; fi
    ct rm -v "$NAME" >/dev/null
    echo "$NAME removed"
  else
    echo "$NAME not present"
  fi
}

status() {
  require_runtime
  if running; then
    ct ps --filter "name=^${NAME}$" --format 'table {{.Names}}\t{{.Image}}\t{{.Status}}\t{{.Ports}}'
    ready && echo "accepting connections" || echo "up but not ready yet"
  else
    echo "$NAME is not running"
  fi
}

run_tests() {
  up >/dev/null
  echo "running the live suite against $IMAGE"
  # Rebuild if the directory is missing **or** its links no longer resolve.
  # Checking only for the directory is what let F-55 persist: the links pointed
  # into a checkout that had been removed, so the directory existed, nothing
  # rebuilt it, and the corpus tests failed with "no examples ran".
  corpus_ok() {
    [ -d "$CORPUS_DIR" ] || return 1
    local any=0
    for l in "$CORPUS_DIR"/*; do
      [ -e "$l" ] || return 1
      any=1
    done
    [ "$any" = 1 ]
  }
  corpus_ok || corpus
  eval "$(dsn_line)"
  eval "$(spec_exports)"
  export FHIR_MARIADB_REQUIRE_DB=1
  # Some live tests reuse a schema within a module. Match live CI by default.
  RUST_TEST_THREADS="${RUST_TEST_THREADS:-1}" cargo test --workspace "$@"
}

case "${1:-up}" in
build)   require_runtime; build ;;
up)      up ;;
down)    down ;;
status)  status ;;
dsn)     dsn_line; spec_exports ;;
corpus)  corpus ;;
logs)    require_runtime; ct logs -f "$NAME" ;;
client)  require_runtime; running || { echo "not running; run: scripts/db.sh up" >&2; exit 1; }; client_cmd ;;
test)    shift; run_tests "$@" ;;
*)       sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//' ; exit 1 ;;
esac
