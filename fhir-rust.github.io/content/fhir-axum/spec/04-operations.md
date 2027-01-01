# 4. Operations

## Configuration

- **SV4.1** **Every environment's configuration MUST be usable.** Settings come
  from environment variables (or `*_FILE` secret mounts for connection strings,
  passwords, PASETO verification keys, and audit-chain HMAC keys; setting both
  direct and file forms stops startup, and secret files readable by group or
  other are refused on Unix) with defaults in code, and there are no
  configuration files. With nothing set, production MUST start with: port 5150
  on loopback, a 32 MB body limit, a 30 second request limit, no CORS headers,
  no compression and JSON logs (`tests/config.rs`). A setting that is set and
  unreadable MUST stop a production start. `FHIR_AXUM_ASSETS` (default
  `assets`) MUST be a directory, and `INTERNAL_PORT`, which would open a second
  port with none of this service's routes on it, MUST NOT be set: either stops
  `check` and `start`, and is named. A `FHIR_LOCO_*` variable, the name
  this crate read before 2026-12-06, MUST stop any start and be named: ignoring
  it would use a default in its place, an empty database among them.

  *History:* this requirement began as "every environment's configuration MUST
  parse", when `config/production.yaml` was empty and production refused to
  start (**F-59**).

- **SV4.2** Resource limits MUST be enforced at the edge, not only at the store:
  a bounded request body, a per-request timeout, a bounded concurrency limit,
  and a maximum in-flight request count, shedding as `503` with `Retry-After`
  rather than queueing. Restates `O10.8`.

  **Met.** Production sets a `32mb` body limit and a `30s` timeout via `axa`,
  and `fhir-axum`'s `InFlightGate` middleware caps concurrent in-flight requests
  on the clinical listener via `FHIR_AXUM_MAX_IN_FLIGHT` (default `512`, `>= 1`),
  shedding excess traffic immediately with `503 Service Unavailable`,
  `Retry-After: 1`, and an `application/fhir+json` `OperationOutcome` before any
  store call (`tests/overload.rs`). Running `$export` jobs are bounded
  separately by `FHIR_AXUM_EXPORT_MAX_JOBS` (`SV2.15c`).

- **SV4.3** Metrics and health endpoints MUST be servable on a **separate bind
  address** from the FHIR® API, so operational endpoints are not exposed to the
  same network as clinical data. Latency MUST be reported as a histogram, not a
  running total, so p99 is answerable. Restates `O10.9`.

  **Met** (served since 2026-08-07; until then there was one listener and no
  `/metrics` at all — **F-58**). `FHIR_AXUM_ADMIN_BIND` names the admin
  socket; unset, no second listener exists, which is the same
  deliberate-exposure posture as `SV4.4`. It serves `/health` (liveness),
  `/ready` (readiness — a mounted store; the two are separate endpoints
  because liveness green over a dead store was this crate's original boot
  bug), and `/metrics` (Prometheus text: request counts by status class, and
  request duration as a fixed-bucket histogram). The admin router carries no
  FHIR route and MUST never grow one: nothing on this listener reads a
  resource.

  Every request MUST be counted, including one that times out or is shed
  (`tests/edge.rs` checks the time-out). Until 2026-12-23 timed-out requests
  were missing (**F-199**).

## Binding

- **SV4.4** The default bind address MUST be loopback. Exposing a FHIR API
  carrying PHI on every interface MUST be a deliberate act by whoever deploys
  it, not a default inherited from a configuration file they did not read.

  This is the only thing standing between the absence of `SV3.11` (no listener
  TLS) and PHI on the wire, which is why it is a MUST rather than a default.

## Logging

- **SV4.5** Production logging MUST NOT print backtraces. A backtrace can carry
  file paths and argument values, and this process handles PHI. The audit chain
  and the access log are the intended record (`PR12.5`).

- **SV4.6** Production logs MUST be machine-parseable (JSON). A log a shipper
  cannot parse is a log nobody reads.

- **SV4.7** A panic MUST become a `500`, not a dropped connection. A client that
  cannot distinguish "server fault" from "network fault" may retry a write it
  should not.

## Deliberate omissions

- **SV4.8** CORS MUST NOT be enabled by default. This API is not for browsers,
  and enabling it invites a credentialed cross-origin request against PHI.

- **SV4.9** Response compression MUST NOT be enabled by default. Compressing
  attacker-influenced responses is the BREACH pattern, and it buys little on
  JSON of this size.

  Both omissions MUST be recorded **where the configuration is**, not only here.
  A disabled feature with no comment reads as an oversight, and the next person
  tidying the file will enable it.

## Supply chain

- **SV4.10** This crate is subject to the same release gates as the ports:
  `cargo deny` and `cargo audit` (`O10.10`), and a published version matching
  its source (`O10.11`).

---

Part of the [fhir-axum specification](index.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
