#!/bin/sh
# Disposable test cluster. Only the final server accepts TCP connections.
set -eu
: "${POSTGRES_USER:?}" "${POSTGRES_PASSWORD:?}" "${POSTGRES_DB:?}"
export PGDATA=/var/lib/pgsql/data PGHOST=/tmp
umask 077
pwfile=$(mktemp)
trap 'rm -f "$pwfile"' EXIT
printf '%s\n' "$POSTGRES_PASSWORD" > "$pwfile"
unset POSTGRES_PASSWORD
initdb --username="$POSTGRES_USER" --pwfile="$pwfile" --auth-host=scram-sha-256 \
  --auth-local=trust --locale=C.UTF-8
rm -f "$pwfile"
trap - EXIT
# initdb authorizes only loopback. The host connects across a container bridge.
echo 'host all all all scram-sha-256' >> "$PGDATA/pg_hba.conf"
# Send diagnostics to the container log instead of a file inside PGDATA.
echo 'logging_collector = off' >> "$PGDATA/postgresql.conf"
pg_ctl -o "-c listen_addresses='' -k /tmp" -w start
createdb -U "$POSTGRES_USER" "$POSTGRES_DB"
pg_ctl -m fast -w stop
exec postgres -k /tmp -c listen_addresses='*' -c max_locks_per_transaction=512 \
  -c max_parallel_maintenance_workers=0 "$@"
