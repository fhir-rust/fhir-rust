# MySQL continuous integration

The [GitHub Actions workflow](../../.github/workflows/fhir-mysql-ci.yml)
starts MySQL Community Server 8.4 on amd64. The `database` job waits for
a TCP query to succeed before running the schema and store tests. Its
`mysql_ddl` suite installs every resource type for R3, R4 and R5. A missing
SQL client fails the required run.

The disposable server uses a self-signed certificate. The ordinary store
tests select `FHIR_MYSQL_SSL_MODE=DISABLED` for this server. The
[dedicated TLS tests](../crates/fhir-mysql-store/tests/main/ssl_live.rs)
select their own modes and check that identity verification rejects the
untrusted certificate.

[Local container instructions](containers.md) cover the separate arm64
image, the SQL client and the sample size for local schema installs.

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
