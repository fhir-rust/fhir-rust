# MariaDB continuous integration

The [GitHub Actions workflow](../../.github/workflows/fhir-mariadb-ci.yml)
uses MariaDB 11.4. The `database` job installs full schemas, exercises the
append-only triggers and checks that exact comparisons preserve trailing
spaces. The generator job steps use the published examples and 10,000
property cases. Store tests run with one test thread.

The ordinary live run opts into plaintext for the disposable service.
[The TLS tests](../crates/fhir-mariadb-store/tests/main/ssl_live.rs)
set the connection modes directly and require `VERIFY_IDENTITY` to fail
against the container's self-signed certificate.

The [TLS-only step](../scripts/test-tls.sh) starts a separate MariaDB
instance on a random loopback port with `require_secure_transport=ON`.
It checks the server refuses plaintext TCP and round-trips an Observation
with `FHIR_MARIADB_SSL_CA` pointing to a temporary CA. It leaves
`FHIR_MARIADB_SSL_MODE` unset to exercise the verifying default.
Run `scripts/test-tls.sh` locally with Podman, OpenSSL and Cargo. CI passes
`--release` to reuse the store suite's build.

Follow the [local container instructions](containers.md) to run the tests
with `FHIR_MARIADB_REQUIRE_DB=1` and a MariaDB or MySQL command-line client.

## Shared checks and releases

GitHub Actions runs the [shared checks](../../agents/release.md#ci-gates).
The per-port Woodpecker files are inactive mirrors. The
[library artifact procedure](../../agents/release.md#woodpecker-library-artifacts)
describes the three crate archives, checksums and SBOMs for a port tag.
The maintainer handles [crates.io publication](../../spec/publishing.md)
separately.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
