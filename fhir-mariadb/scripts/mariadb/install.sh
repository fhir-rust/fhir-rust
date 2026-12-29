#!/bin/sh
set -eu
# MariaDB's RPM signing key, fingerprint 177F4010FE56CA3336300305F1656F24C74CD1D8.
key=/etc/pki/rpm-gpg/MariaDB-Server-GPG-KEY
curl -fsSL --retry 3 https://supplychain.mariadb.com/MariaDB-Server-GPG-KEY -o "$key"
echo "00adb387f4c12e8982cfc28165d225695621494354cd58108c6845063bfb74b5  $key" | sha256sum -c -
cat >/etc/yum.repos.d/mariadb.repo <<'REPO'
[mariadb]
name=MariaDB 11.4
baseurl=https://rpm.mariadb.org/11.4/rhel/9/$basearch
module_hotfixes=1
gpgkey=file:///etc/pki/rpm-gpg/MariaDB-Server-GPG-KEY
gpgcheck=1
REPO
dnf install -y --setopt=install_weak_deps=False --setopt=gpgcheck=True \
  MariaDB-server MariaDB-client util-linux
mariadbd --version | grep -E ' 11\.4\.'
rpm -qa --qf '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}\n' | sort > /usr/share/mariadb-test-packages.txt
