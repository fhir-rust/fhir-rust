#!/bin/sh
# The TLS job also uses the openssl CLI to check server configuration.
set -eu
dnf install -y --setopt=install_weak_deps=False --setopt=gpgcheck=True \
  postgresql19-server postgresql19 openssl
test "$(id -u postgres):$(id -g postgres)" = 26:26
postgres --version | grep -E '^postgres \(PostgreSQL\) 19\.'
rpm -qa --qf '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}\n' | sort > /usr/share/postgres-test-packages.txt
