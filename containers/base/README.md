# Minimal Debian Shared Base (`mmdebstrap` + Buildah)

The default [`Containerfile`](../../Containerfile) uses `FROM scratch` for
static `musl` builds of `fhir-axum` and `fhir_axum-init`. This directory holds
the version-controlled shared base recipe for workloads that genuinely need a
minimal `glibc` filesystem — for example, deployments loading Oracle Instant
Client ([optional Oracle image](../../doc/containerization-with-podman.md#oracle-backend), `SV1.10a`) or other dynamically linked libraries.

## Contents

- [`packages.txt`](packages.txt) — explicit minimal runtime package list
  (`base-files`, `ca-certificates`, `libaio1`, `libc6`, `tzdata`).
- [`build-debian-base.sh`](build-debian-base.sh) — bootstraps Debian
  `bookworm` (`main`, `bookworm-updates`, `bookworm-security`) from
  GPG-verified packages via `mmdebstrap --mode=unshare`, slices the bootstrap
  tarball down to the runtime dependency closure of `packages.txt` (preserving
  merged-`/usr` paths, symlinks, CA bundle, and filtered `dpkg` status for
  Trivy scanning while dropping `apt`, `dpkg` binaries, and shells), builds a
  single-layer OCI image via `buildah from scratch`, sets non-root
  `USER 65532:65532`, records exact installed versions in
  `/usr/share/doc/base-manifest.txt`, and writes
  `target/containers/debian-base-oci.tar`.
- [`test-debian-base.sh`](test-debian-base.sh) — verifies the non-root config,
  required CA/user/NSS files, absence of `apt`/`curl`/`gcc`, and runs `trivy`
  when installed.

## Rebuild

On a Linux host with `mmdebstrap`, `debian-archive-keyring`, and `buildah`:

```sh
./containers/base/build-debian-base.sh
./containers/base/test-debian-base.sh
```

Replace the Debian mirror with an internal signed mirror if required:

```sh
DEBIAN_MIRROR=https://mirror.example.org/debian \
DEBIAN_RELEASE=bookworm \
./containers/base/build-debian-base.sh
```

## Security updates and ownership

- **Owner:** Joel Parker Henderson (sole maintainer per
  [`MAINTAINERS.md`](../../MAINTAINERS.md)).
- **Cadence:** rebuilt and rescanned weekly (Monday, 03:00 UTC) by
  [`.github/workflows/containers-ci.yml`](../../.github/workflows/containers-ci.yml)
  (`shared-base` job).
- Update `DEBIAN_RELEASE` or `packages.txt` by pull request when Debian point
  releases or security advisories ship, then re-run `test-debian-base.sh`.
