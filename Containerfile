# Rootless Podman Containerfile for fhir-axum (spec/containerization-with-podman/).
#
# Supply chain:
#   - Base builder: registry.fedoraproject.org/fedora:43 (Fedora 43, 2026-12-25)
#   - Zero Docker Hub or Google registry/service dependencies.
#   - rustup-init 1.29.4 is downloaded from static.rust-lang.org and verified
#     against pinned SHA-256 checksums for x86_64 and aarch64.
#   - Rust toolchain pinned to 1.101.0 (matches rust-toolchain.toml).
#   - Final runtime stage is `FROM scratch` holding statically linked musl
#     binaries (`fhir_axum-cli` and `fhir_axum-init`), verified via `readelf`
#     to have zero INTERP and zero NEEDED shared libraries.
#
# Offline rebuild:
#   podman build --target toolchain -t localhost/fhir-rust-toolchain:cached .
#   podman build --no-cache --network=none --pull=never \
#     --build-arg BUILDER_BASE=localhost/fhir-rust-toolchain:cached \
#     --build-arg CARGO_OFFLINE=true .

ARG BUILDER_BASE=toolchain
# Fedora 43 (2026-12-25), multi-arch OCI index (amd64, arm64)
FROM registry.fedoraproject.org/fedora:43@sha256:540a478fc25d266a6c63f13050b6dfd6232e9937c8af9025e7eb3c4e6e7d8a51 AS toolchain

ARG RUST_VERSION=1.101.0
ARG RUSTUP_VERSION=1.29.4
ARG RUSTUP_SHA256_X86_64=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13
ARG RUSTUP_SHA256_AARCH64=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

RUN set -eu; \
    dnf install -y --setopt=install_weak_deps=False \
      ca-certificates \
      tzdata \
      gcc \
      clang \
      lld \
      cmake \
      make \
      perl \
      musl-gcc \
      musl-libc-static \
      musl-devel \
      kernel-headers \
      binutils \
      file \
      findutils \
      tar \
      xz \
      curl-minimal \
      python3 \
    && dnf clean all \
    && arch="$(uname -m)" \
    && musl_inc="/usr/${arch}-linux-musl/include" \
    && mkdir -p "$musl_inc" \
    && for d in linux asm asm-generic mtd; do \
         if [ -e "/usr/include/${d}" ] && [ ! -e "${musl_inc}/${d}" ]; then \
           ln -s "/usr/include/${d}" "${musl_inc}/${d}"; \
         fi; \
       done \
    && case "$arch" in \
         x86_64)  gnu_triple="x86_64-unknown-linux-gnu";  musl_triple="x86_64-unknown-linux-musl";  want_sha="$RUSTUP_SHA256_X86_64" ;; \
         aarch64) gnu_triple="aarch64-unknown-linux-gnu"; musl_triple="aarch64-unknown-linux-musl"; want_sha="$RUSTUP_SHA256_AARCH64" ;; \
         *) echo "unsupported architecture: $arch" >&2; exit 1 ;; \
       esac \
    && curl -sSfL "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${gnu_triple}/rustup-init" -o /tmp/rustup-init \
    && echo "${want_sha}  /tmp/rustup-init" | sha256sum -c - \
    && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --no-modify-path --profile minimal \
         --default-toolchain "${RUST_VERSION}" \
         --target "${musl_triple}" \
    && rm -f /tmp/rustup-init \
    && rustc --version \
    && cargo --version

ENV RUSTUP_TOOLCHAIN=${RUST_VERSION}

FROM ${BUILDER_BASE} AS builder

ARG CARGO_OFFLINE=false

WORKDIR /src
COPY . /src

RUN set -eu; \
    arch="$(uname -m)"; \
    case "$arch" in \
      x86_64)  target="x86_64-unknown-linux-musl";  target_upper="X86_64_UNKNOWN_LINUX_MUSL";  target_lower="x86_64_unknown_linux_musl" ;; \
      aarch64) target="aarch64-unknown-linux-musl"; target_upper="AARCH64_UNKNOWN_LINUX_MUSL"; target_lower="aarch64_unknown_linux_musl" ;; \
      *) echo "unsupported architecture: $arch" >&2; exit 1 ;; \
    esac; \
    offline_flag=""; \
    if [ "$CARGO_OFFLINE" = "true" ]; then \
      if [ ! -d /src/.cargo-vendor ]; then \
        echo "error: CARGO_OFFLINE=true requires /src/.cargo-vendor in build context" >&2; \
        exit 1; \
      fi; \
      mkdir -p /src/.cargo; \
      printf '%s\n' \
        '[source.crates-io]' \
        'replace-with = "vendored-sources"' \
        '' \
        '[source.vendored-sources]' \
        'directory = "/src/.cargo-vendor"' \
        > /src/.cargo/config.toml; \
      offline_flag="--offline"; \
    fi; \
    export "CC_${target_lower}=musl-gcc"; \
    export "CARGO_TARGET_${target_upper}_LINKER=rust-lld"; \
    export "CARGO_TARGET_${target_upper}_RUSTFLAGS=-C target-feature=+crt-static -C link-self-contained=yes"; \
    export CARGO_PROFILE_RELEASE_STRIP=symbols; \
    export CARGO_BUILD_TARGET_DIR=/tmp/cargo-target; \
    export CARGO_TARGET_DIR=/tmp/cargo-target; \
    cargo build \
      --manifest-path /src/fhir-axum/Cargo.toml \
      --release \
      --locked \
      ${offline_flag} \
      --target "$target" \
      --bin fhir_axum-cli \
      --bin fhir_axum-init; \
    mkdir -p \
      /rootfs/usr/local/bin \
      /rootfs/usr/share/fhir-axum/assets \
      /rootfs/etc/ssl/certs \
      /rootfs/usr/share \
      /rootfs/var/lib/fhir-axum/data \
      /rootfs/var/lib/fhir-axum/exports \
      /rootfs/tmp \
      /rootfs/run/secrets \
      /rootfs/LICENSES; \
    for bin in fhir_axum-cli fhir_axum-init; do \
      src_bin="/tmp/cargo-target/${target}/release/${bin}"; \
      if readelf -l "$src_bin" | grep -q 'INTERP'; then \
        echo "ERROR: ${bin} is dynamically linked (has PT_INTERP)" >&2; \
        readelf -l "$src_bin" >&2; \
        exit 1; \
      fi; \
      if readelf -d "$src_bin" | grep -q '(NEEDED)'; then \
        echo "ERROR: ${bin} has dynamic library dependencies (DT_NEEDED)" >&2; \
        readelf -d "$src_bin" >&2; \
        exit 1; \
      fi; \
      install -m 0555 "$src_bin" "/rootfs/usr/local/bin/${bin}"; \
    done; \
    cp /etc/pki/tls/certs/ca-bundle.crt /rootfs/etc/ssl/certs/ca-certificates.crt; \
    chmod 0444 /rootfs/etc/ssl/certs/ca-certificates.crt; \
    cp -a /usr/share/zoneinfo /rootfs/usr/share/zoneinfo; \
    printf 'root:x:0:0:root:/nonexistent:/sbin/nologin\nfhir:x:65532:65532:fhir-axum:/var/lib/fhir-axum:/sbin/nologin\n' > /rootfs/etc/passwd; \
    printf 'root:x:0:\nfhir:x:65532:\n' > /rootfs/etc/group; \
    printf 'hosts: files dns\n' > /rootfs/etc/nsswitch.conf; \
    chmod 0444 /rootfs/etc/passwd /rootfs/etc/group /rootfs/etc/nsswitch.conf; \
    for engine in sqlite postgresql mysql mariadb mssql oracle; do \
      cp "/src/fhir-${engine}/crates/fhir-${engine}-map/assets/"*.json.gz /rootfs/usr/share/fhir-axum/assets/; \
    done; \
    chmod 0444 /rootfs/usr/share/fhir-axum/assets/*.json.gz; \
    install -D -m 0444 /src/fhir-axum/Cargo.lock /rootfs/usr/share/doc/fhir-axum/Cargo.lock; \
    cp /src/LICENSE.md /rootfs/LICENSE.md; \
    cp -a /src/LICENSES/. /rootfs/LICENSES/; \
    chmod 0444 /rootfs/LICENSE.md /rootfs/LICENSES/*; \
    chown 65532:65532 /rootfs/var/lib/fhir-axum /rootfs/var/lib/fhir-axum/data /rootfs/var/lib/fhir-axum/exports /rootfs/tmp; \
    chmod 0755 /rootfs/var/lib/fhir-axum; \
    chmod 0700 /rootfs/var/lib/fhir-axum/data /rootfs/var/lib/fhir-axum/exports /rootfs/tmp; \
    chmod 0555 /rootfs/run/secrets; \
    rm -rf /tmp/cargo-target

FROM scratch AS runtime

LABEL org.opencontainers.image.title="fhir-axum" \
      org.opencontainers.image.description="HL7® FHIR® RESTful API server (static musl build, rootless Podman)" \
      org.opencontainers.image.source="https://github.com/fhir-rust/fhir-rust" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0"

COPY --from=builder /rootfs/ /

USER 65532:65532
WORKDIR /var/lib/fhir-axum

ENV APP_ENV=production \
    FHIR_AXUM_ASSETS=/usr/share/fhir-axum/assets \
    FHIR_AXUM_DB=/var/lib/fhir-axum/data/fhir.sqlite \
    FHIR_AXUM_EXPORT_DIR=/var/lib/fhir-axum/exports \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    TZ=UTC

EXPOSE 5150

ENTRYPOINT ["/usr/local/bin/fhir_axum-cli"]
CMD ["start"]
