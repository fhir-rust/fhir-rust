#!/usr/bin/env bash
set -eu
exec "$(dirname "$0")/container-mirror.sh" mysql "$@"
