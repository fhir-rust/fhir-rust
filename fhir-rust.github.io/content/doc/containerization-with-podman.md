# Containerization with Podman

Operational guide, dependency inventory, and independence test record for the
rules in [`spec/containerization-with-podman/`](../spec/containerization-with-podman/index.md).

## Building and running `fhir-axum`

The root [`Containerfile`](../Containerfile) builds statically linked `musl`
binaries (`fhir_axum-cli` and `fhir_axum-init`) on Fedora 43 and copies them
into a `FROM scratch` runtime image with CA certificates, `tzdata`,
`/etc/passwd`, `/etc/group`, `/etc/nsswitch.conf`, all 18 relational map assets
(`r3`/`r4`/`r5` for all six engines), and repository licenses. No compiler,
package manager, shell, or debugging tool enters the runtime stage.

```sh
# Build with rootless Podman (Docker Hub and Google registries blocked)
./scripts/container-build.sh

# Smoke-test under full runtime restrictions (non-root, read-only, cap-drop=ALL,
# no-new-privileges, Podman secret mounts, loopback bindings, DNS + TLS,
# graceful SIGTERM shutdown, and persistent volume restart survival)
./scripts/container-smoke-test.sh

# Generate CycloneDX SBOM, scan with Trivy + cargo-deny, emit SLSA provenance,
# compute SHA256SUMS, and sign with an independent Ed25519 SSH key
CONTAINER_SIGNING_KEY=~/.ssh/id_ed25519 \
  ./scripts/container-verify-release.sh

# Verify a transferred release bundle offline against a separately trusted key
./scripts/container-verify-release.sh \
  --verify-only \
  --bundle-dir target/containers \
  --trusted-pubkey /path/to/trusted.pub \
  --signer-identity release@fhir-rust.local
```

### Runtime defaults and permissions

| Control | Value |
| --- | --- |
| User / group | `65532:65532` (explicit non-root UID:GID, separate from rootless Podman user namespace mapping) |
| Root filesystem | `--read-only` |
| Linux capabilities | `--cap-drop=ALL` |
| Privilege escalation | `--security-opt=no-new-privileges:true` |
| Writable paths | `/tmp` (`tmpfs`, `rw,noexec,nosuid,nodev,size=64m,mode=1777`), `/var/lib/fhir-axum/exports` (`tmpfs`, `rw,noexec,nosuid,nodev,size=64m,mode=1777`), and durable database volume at `/var/lib/fhir-axum/data` (for SQLite) |
| Resource limits | `--pids-limit=128 --memory=512m --cpus=2` (adjustable per deployment) |
| Local port binding | `127.0.0.1` loopback only |
| Secrets | Mounted via Podman `--secret` to `/run/secrets/*` (`0400`, `65532:65532`) and referenced via `*_FILE` environment variables (`FHIR_AXUM_PASETO_PUBLIC_KEY_FILE`, `FHIR_SQLITE_CHAIN_KEY_FILE`, `FHIR_AXUM_PG_DSN_FILE`, `FHIR_AXUM_MYSQL_DSN_FILE`, `FHIR_AXUM_MARIADB_DSN_FILE`, `FHIR_AXUM_MSSQL_DSN_FILE`, `FHIR_AXUM_ORACLE_CONNECT_FILE`, `FHIR_AXUM_ORACLE_R{3,4,5}_PASSWORD_FILE`) |
| Entrypoint | Exec-form `["/usr/local/bin/fhir_axum-cli"]` with `CMD ["start"]` (no shell) |

No workload permissions beyond these defaults are required for SQLite or
networked PostgreSQL/MySQL/MariaDB/SQL Server deployments.

### Schema initialization

Use the companion `fhir_axum-init` binary as a one-shot job sharing the same
backend settings, `*_FILE` secret mounts, and release verification (`SV1.2a`):

```sh
podman run --rm --user 65532:65532 --read-only --cap-drop=ALL \
  --security-opt=no-new-privileges:true \
  -v fhir-data:/var/lib/fhir-axum/data \
  -e FHIR_AXUM_DB=/var/lib/fhir-axum/data/fhir.sqlite \
  --entrypoint /usr/local/bin/fhir_axum-init \
  localhost/fhir-rust/fhir-axum:dev r5
```

### Shared minimal Debian base (`mmdebstrap` + Buildah)

For dynamically linked deployments that cannot use `FROM scratch` (for example,
Oracle Instant Client under `SV1.10a`), [`containers/base/`](../containers/base/README.md)
provides a version-controlled `mmdebstrap` + Buildah recipe built from signed
Debian packages with `USER 65532:65532` and a recorded package manifest.

### Self-hosted registry (`zot`)

[`containers/zot/config.json`](../containers/zot/config.json) configures a
loopback-bound [zot](https://zotregistry.dev/) OCI Distribution v1.1 registry.
Publish a verified archive with:

```sh
./scripts/container-verify-release.sh \
  --bundle-dir target/containers \
  --publish-registry 127.0.0.1:5000/fhir-rust/fhir-axum
```

## Dependency and supply-chain inventory

Every container image pinned in [`containers/images.lock`](../containers/images.lock)
and every external build/test/CI/signing dependency is listed below, along with
how to replace it.

### Container images (`containers/images.lock`)

| Key | Image | Version / role | Status | Replacement / alternative |
| --- | --- | --- | --- | --- |
| `builder-fedora` | `registry.fedoraproject.org/fedora:43` | Fedora 43 (2026-12-25) — `Containerfile` build stage & SQLite test container | Independent | Internal Fedora mirror or `containers/base/build-debian-base.sh` |
| `oracle-test` | `ghcr.io/gvenzl/oracle-free:23-slim-faststart` | Oracle Database Free 23 slim-faststart (2026-12-25) — Oracle live test DB | Independent of Docker/Google | Mirror to `zot` or override `FHIR_ORACLE_IMAGE` |
| `mssql-test` | `mcr.microsoft.com/mssql/server:2022-latest` | SQL Server 2022 Developer amd64 (2026-12-25) — MSSQL live test DB | Independent of Docker/Google | Mirror to `zot` or override `FHIR_MSSQL_IMAGE` |
| `woodpecker-release` | `codeberg.org/woodpecker-plugins/release:latest` | Woodpecker release plugin (2026-12-25) — Codefloe release upload | Independent | Self-hosted plugin binary or `curl` release API upload |
| `postgres-test` | `docker.io/library/postgres:19` | PostgreSQL 19 (2026-12-25) — PostgreSQL live test DB (CI & `db.sh`) | **Flagged (`docker.io`)** | Build PostgreSQL from signed Debian PGDG packages via `mmdebstrap` + Buildah, publish to `zot`, and set `FHIR_POSTGRESQL_IMAGE` |
| `mysql-test` | `docker.io/library/mysql:8.4` | MySQL 8.4 LTS (2026-12-25) — MySQL live test DB (CI & `db.sh`) | **Flagged (`docker.io`)** | Use `container-registry.oracle.com/mysql/community-server` or distro packages in `mmdebstrap`, publish to `zot`, and set `FHIR_MYSQL_IMAGE` |
| `mariadb-test` | `docker.io/library/mariadb:11.4` | MariaDB 11.4 LTS (2026-12-25) — MariaDB live test DB (CI & `db.sh`) | **Flagged (`docker.io`)** | Build MariaDB 11.4 from signed `deb.mariadb.org` Debian packages via `mmdebstrap` + Buildah, publish to `zot`, and set `FHIR_MARIADB_IMAGE` |
| `woodpecker-rust` | `docker.io/library/rust:1` | Rust 1.x (2026-12-25) — inactive per-port Woodpecker mirror | **Flagged (`docker.io`)** | Use `localhost/fhir-rust-toolchain:cached` built from `Containerfile --target toolchain` and pushed to `zot` |

### Non-image dependencies

| Category | Source | Used by | Replacement |
| --- | --- | --- | --- |
| Rust toolchain installer | `static.rust-lang.org/rustup/archive/1.29.4/` (SHA-256 verified) | `Containerfile` `toolchain` stage | Mirror tarball internally or cache `localhost/fhir-rust-toolchain:cached` |
| Rust crate registry | `crates.io` / `static.crates.io` | Cargo builds & `check-published-match.sh` | `cargo vendor` (used by `--offline` rebuilds) or internal sparse registry |
| Fedora RPM mirrors | Fedora Project `dnf` repositories | `Containerfile` `toolchain` stage, `fhir-sqlite/scripts/db.sh` | Internal signed RPM mirror |
| Debian APT mirror | `deb.debian.org/debian` (GPG-verified with `debian-archive-keyring`) | `containers/base/build-debian-base.sh` | `DEBIAN_MIRROR=https://mirror.example.org/debian` |
| Ubuntu APT mirror | Hosted runner APT | CI jobs (`podman`, `mmdebstrap`, `libaio1t64`) | Internal signed APT mirror or pre-baked runner VM |
| Tool downloads | `github.com/aquasecurity/trivy` (`v0.77.0`, SHA-256 verified), `github.com/project-zot/zot` (`v2.1.24`, SHA-256 verified), `github.com/rust-lang/mdBook` (`v0.4.52`), `download.oracle.com` (Instant Client `23.26.4`, SHA-256 verified), `github.com/axodotdev/cargo-dist` (`v0.14.1`) | CI workflows | Mirror verified release tarballs internally |
| HL7® FHIR® definitions & examples | `hl7.org/fhir/{STU3,R4,R5}` zip archives | Live DB CI corpus jobs | Vendored checkout under `fhir/doc/fhir-specifications` (`FHIR_<PORT>_SPEC_DIR`) |
| Vulnerability databases | `RUSTSEC` (`rustsec/advisory-db` via `cargo-deny`), Trivy DB (`ghcr.io/aquasecurity/trivy-db`) | `fhir-security.yml`, `container-verify-release.sh` | Mirror advisory DB internally and pass `--skip-db-update` |
| Signing & provenance | Local Ed25519 SSH key (`ssh-keygen -Y sign`, public key in `.github/jph-code-signing.pub`); optional local `cosign --key ... --tlog-upload=false` | `container-verify-release.sh`, `MAINTAINERS.md` | No Google Fulcio or Rekor dependency |
| Identity provider / runtime auth | Deployer-supplied Ed25519 issuer signing PASETO `v4.public` tokens | `fhir-axum` (`SV3.2`–`SV3.5`) | Any issuer producing Ed25519 PASETO `v4.public` tokens |
| CI provider & release hosting | GitHub Actions / GitHub Releases (canonical), GitLab & Codefloe mirrors | Hosted automation | All build, smoke, scan, sign, and transfer commands live in `scripts/` and run on any Linux runner or laptop |

## Digest updates, rescanning, and exceptions

- **Digest update proposals:** Run `./scripts/update-container-digests.sh --check`
  (or `--update` to rewrite `containers/images.lock` and synchronized references).
  `.github/dependabot.yml` also schedules weekly `docker` updates for
  `Containerfile`, and `.github/workflows/containers-ci.yml` runs a weekly
  Monday 03:00 UTC rescan and digest-update proposal job.
- **Exception register:** [`containers/exceptions.toml`](../containers/exceptions.toml).
  Fixable `HIGH`/`CRITICAL` findings and Known Exploited Vulnerabilities always
  block a release. Unfixed `HIGH`/`CRITICAL` findings require `id`, `package`,
  `reason`, `owner`, `mitigation`, and a non-expired `expires` date (`YYYY-MM-DD`),
  checked by both `scripts/check-containers.sh` and
  `scripts/container-verify-release.sh`.

## Static gate

```sh
./scripts/test-check-containers.sh   # 15 mutation self-tests (T11.10)
./scripts/check-containers.sh        # zero-network policy check
```

Wired into `bin/ci-local` and `.github/workflows/gates.yml`.

## Recorded independence test results

Measured on **2026-12-26** (`2026-12-26T09:28:33Z`) on `Darwin` (`arm64`) with
rootless Podman and Trivy `v0.77.0` (`--skip-db-update`). Machine-readable
report: `target/containers/independence-report.json`.

- **Verified `FROM scratch` OCI image digest (`fhir-axum 0.6.3`):**
  `sha256:ade82e9c078a7e2ccf0ebb284d0eb9aa2e5745a289cfd031fc5ecd91d9a2430f`
- **Hosted Linux verification ([GitHub Actions run 51933855153](https://github.com/fhir-rust/fhir-rust/actions/runs/51933855153), `8c4f443d`):**
  native `amd64` and `arm64` `Build, smoke-test, scan, sign` (including full 6/6
  DNS + `verify-full` TLS inside `FROM scratch`, 459-crate CycloneDX 1.5 SBOM,
  `ghcr.io` Trivy `v0.77.0` image + SBOM scan with 0 blocking / 0 exempted,
  SLSA v1.0 provenance, and Ed25519 SSH signature) and `Clean-runner verify,
  load, smoke-test, and zot publish` **passed**. `Minimal Debian shared base
  (mmdebstrap + Buildah)` on `d286106b` (sliced `bookworm` + updates + security
  closure) awaits the hosted runner queue.

| Check | Status | Notes |
| --- | --- | --- |
| Independent rootless Podman build & smoke test | **Passed** | Built from digest-pinned `registry.fedoraproject.org/fedora:43` with Docker Hub and Google registries/CLIs blocked; static `musl` binaries (`fhir_axum-cli`, `fhir_axum-init`) verified via `readelf` to have zero `PT_INTERP` and zero `DT_NEEDED`; smoke-tested under `65532:65532`, `--read-only`, `--cap-drop=ALL`, `no-new-privileges`, Podman `--secret` `*_FILE` mounts, and `127.0.0.1` loopback bindings (`/health`, `/ready`, `/metrics`, `401` enforcement, HL7® FHIR® R5 `Patient` CRUD + search, graceful `SIGTERM` exit `0`, persistent volume survival across restart, DNS + `verify-full` TLS positive/negative/in-image CA bundle checks inside `FROM scratch`). |
| Offline rebuild (`--network=none`) | **Passed** | Cached `toolchain` stage + `cargo vendor` offline context rebuilt with `--no-cache --network=none --pull=never` (`localhost/fhir-rust/fhir-axum:offline`). |
| SBOM, vulnerability scan, provenance, and signing | **Passed** | CycloneDX 1.3 SBOM (`313` locked Rust components via `cargo-cyclonedx`), `cargo-deny` (`advisories ok, bans ok, licenses ok, sources ok`), Trivy `v0.77.0` image + SBOM scans (`0` blocking `HIGH`/`CRITICAL` findings, `0` exempted), SLSA v1.0 / in-toto provenance, `SHA256SUMS`, and independent Ed25519 SSH signature (`ssh-keygen -Y sign`). |
| Isolated transfer, verify, load, and `--pull=never` smoke test | **Passed** | Copied archive + metadata + signature to an isolated directory, removed the local image tag, verified offline (`--verify-only`) against a separately trusted public key, ran `podman load`, and re-ran all 6 smoke tests with `--pull=never`. |
| `mmdebstrap-shared-base` | **Skipped** | Host OS is `Darwin`; built and tested on Linux in `.github/workflows/containers-ci.yml` (`shared-base` job). |
| `multi-arch-second-platform` (`amd64`) | **Passed (CI)** | Skipped locally (`arm64` host); native `amd64` + `arm64` matrix and clean-runner verify/load/smoke/`zot` publish passed in [run 51933855153](https://github.com/fhir-rust/fhir-rust/actions/runs/51933855153). |

**Remaining flagged `docker.io` dependencies** (all test databases or inactive
mirrors listed in `containers/images.lock`; none are used to build or run
`fhir-axum`): `postgres-test`, `mysql-test`, `mariadb-test`, and
`woodpecker-rust` (`woodpecker-debian` was replaced by digest-pinned
`registry.fedoraproject.org/fedora:43`). See the replacement table under
[Dependency and supply-chain inventory](#dependency-and-supply-chain-inventory).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
