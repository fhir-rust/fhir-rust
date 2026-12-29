# SQLite continuous integration

The [GitHub Actions workflow](../../.github/workflows/fhir-sqlite-ci.yml)
installs the `sqlite3` executable for the `database` job. The schema suite
executes the generated DDL in SQLite. The store suite runs in process.
There is no network link to test for TLS.

The job downloads FHIR® definitions and examples and requires the corpus
to be present for the generator checks. It sets
`FHIR_SQLITE_PROPTEST_CASES=10000` for the property tests. See
[local containers](containers.md) to use the pinned environment locally.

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
