# PostgreSQL continuous integration

The [GitHub Actions workflow](../../.github/workflows/fhir-postgresql-ci.yml)
runs two database jobs against PostgreSQL 19.

- `database` downloads the FHIR® examples, runs the generator checks and
  serializes the store tests to stay within the server's lock budget.
  It repeats the audit suite with a disposable key to cover keyed writes,
  verification and checkpoints.
- `tls-database` configures a server that accepts only TLS. It first checks
  that a plaintext connection fails. The client tests then use a trusted
  test certificate. The Woodpecker mirror has no corresponding TLS-only job.

See [local containers](containers.md) to run the live suite. Set
`FHIR_POSTGRESQL_REQUIRE_DB=1` when a missing server must fail the run.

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
