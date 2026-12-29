#!/bin/sh
# Only use the empty-password test account on disposable, isolated networks.
set -eu
test "${MARIADB_ALLOW_EMPTY_ROOT_PASSWORD:-}" = 1
datadir=/var/lib/mysql/fhir-test
umask 077
mariadb-install-db --no-defaults --datadir="$datadir" --skip-test-db \
  --auth-root-authentication-method=normal
cat > /tmp/init.sql <<'SQL'
CREATE USER 'root'@'%' IDENTIFIED BY '';
GRANT ALL PRIVILEGES ON *.* TO 'root'@'%' WITH GRANT OPTION;
SQL
exec mariadbd --no-defaults --datadir="$datadir" --init-file=/tmp/init.sql \
  --pid-file=/tmp/mariadb.pid --socket=/var/lib/mysql/mysql.sock \
  --bind-address=0.0.0.0 --skip-name-resolve --character-set-server=utf8mb4 "$@"
