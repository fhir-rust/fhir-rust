# Oracle continuous integration

The [GitHub Actions workflow](../../.github/workflows/fhir-oracle-ci.yml)
separates two kinds of tests.

- `corpus` uses FHIR® definitions and examples for round trips and
  property tests. These checks can run without Oracle.
- `database` provisions Oracle Database Free, verifies the Instant Client
  download by SHA-256 and checks generated DDL, append-only triggers and
  boolean constraints. It creates the version users before running the
  store suite.

See [local containers](containers.md) for the client and server setup.
The Woodpecker database file only reports where to find the active gate.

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
