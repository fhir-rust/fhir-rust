# SQL Server continuous integration

The [GitHub Actions workflow](../../.github/workflows/fhir-mssql-ci.yml)
provisions SQL Server 2022 Developer. The `database` job runs the generated
T-SQL, round trips the FHIR® examples and exercises store operations and
upgrades. It requires a live server through `FHIR_MSSQL_REQUIRE_DB=1`.

The test DSN trusts the container's self-signed certificate for the store
suite. [The TLS tests](../crates/fhir-mssql-store/tests/main/ssl_live.rs)
also connect with `TrustServerCertificate=false` to check rejection.
See [local containers](containers.md) for the database setup.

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
