# fhir-axum

[![CI](https://github.com/fhir-rust/fhir-rust/actions/workflows/fhir-axum-ci.yml/badge.svg?branch=main)](https://github.com/fhir-rust/fhir-rust/actions/workflows/fhir-axum-ci.yml)

A FHIR® RESTful API server: Rust, [Axa](https://crates.io/crates/axa),
[Axum](https://github.com/tokio-rs/axum), Tokio and Hyper.

The HTTP half of this repository's FHIR persistence. The engine-agnostic
storage half is [`fhir-store`](https://crates.io/crates/fhir-store); the SQL
engines are the six `fhir-<engine>` ports.

This project is the HTTP surface for the FHIR database libraries in the same
monorepo — not sibling repositories, which is what this line said until
2026-08-03; all four families live in `fhir-rust/fhir-rust` (**F-11**). Those
libraries — `fhir-sqlite`, `fhir-mysql`, `fhir-mariadb`, `fhir-postgresql`,
`fhir-mssql`, and `fhir-oracle` (all six at Store level or above since
**F-65**/**F-68**; an earlier revision called the last two "the two
scaffolds") — are deliberately embeddable and carry no server of their own
(`C0.17`, `C0.18`), so that a program wanting FHIR storage does not also acquire
a web framework. The split is the point: storage guarantees live in the library,
HTTP lives here.

**Specification: [`spec/index.md`](spec/index.md)**, ids `SV1.x`–`SV4.x`, added
2026-08-03. Every externally visible promise below is a numbered requirement
there — `410` versus `404` is `SV2.4`, `If-Match` is `SV2.5`, the
CapabilityStatement is `SV2.8`–`SV2.11`, PASETO is `SV3.2`–`SV3.6`.

What this crate does **not** do is recorded at its own id rather than in a list
that drifts: within `$export`, no `_since` and no compartment exports — the
served slice's edges are stated in `SV2.15` itself. The listener
speaks plain HTTP behind a TLS-terminating proxy, and `SV3.11` enforces
that posture: a non-loopback bind refuses to boot unless
`FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true` acknowledges the proxy.
(Conditional create, the admin plane, system-level async Bulk Data `$export`,
and `SV4.2` edge load shedding are all served: `SV2.14` and `SV4.3` since
2026-08-07, `SV2.15` since 2026-08-09, and `SV4.2` via
`FHIR_AXUM_MAX_IN_FLIGHT` defaulting to 512. Set `FHIR_AXUM_ADMIN_BIND`
for `/health`, `/ready`, and `/metrics` on their own listener;
`FHIR_AXUM_EXPORT_DIR`/`FHIR_AXUM_EXPORT_TTL_SECS` govern where export
files live and how long after their job ends, and `FHIR_AXUM_EXPORT_MAX_JOBS`
how many exports run at once, default 4.)

## What belongs where

Everything this service claims — versioned history, the tamper-evident audit
chain, search semantics, GDPR erasure, decimal fidelity — is the storage crate's
work. This layer translates HTTP to store calls and back, and its own job is
narrow: get the status codes right.

Where the store draws a distinction, the HTTP layer has to preserve it. A
resource that was deleted answers **410 Gone**; one that never existed answers
**404 Not Found**. Collapsing those would tell a caller that a record it once
held never was.

## Running it

The library owns schema installation, so a database is prepared with the
storage crate or the companion `fhir_axum-init` binary and served from here:

```sh
export FHIR_AXUM_DB=/path/to/fhir.sqlite
export FHIR_AXUM_ASSETS=../fhir-sqlite/crates/fhir-sqlite-map/assets
cargo run --bin fhir_axum-init -- r5
cargo run --bin fhir_axum-cli -- start
```

`fhir_axum-init [r3] [r4] [r5]` is idempotent when the installed schema
matches the asset checksum and refuses to overwrite a schema installed from a
different map. Both variables have defaults (`fhir.sqlite` and `assets`). A FHIR
version is mounted only if its schema is actually installed — an empty database
would otherwise advertise a CapabilityStatement for resources that cannot be
read, and a server lying about what it can do is worse than one admitting it
serves nothing.

Backends are selected by configuration rather than by Cargo feature, so a
deployment can change engine without a rebuild.

### Upgrading

A release can change the map a schema was made from. The server then refuses to
start, and `fhir_axum-init` refuses the schema. Stop the server, **back up the
database** (every version's file or schema; an upgrade cannot be undone), and
run the upgrade with the same settings and the new release's assets:

```sh
fhir_axum-cli upgrade          # every installed version
fhir_axum-cli upgrade r3 r5    # or those named
```

A change that would drop a table or a column is refused, naming the first, unless
you add `--allow-destructive`: what they hold is then lost. A change that moves
data is refused unless you add `--reshred-moved`. The database account needs the
right to create and alter tables (`SV1.2b`).

For container deployments, the repository root [`Containerfile`](../Containerfile)
builds static `musl` `fhir_axum-cli` and `fhir_axum-init` binaries into a
non-root (`65532:65532`) `FROM scratch` OCI image with rootless Podman — see
[`../doc/containerization-with-podman.md`](../doc/containerization-with-podman.md).

## Terminology (SNOMED CT®)

Optional, and off unless configured (`SV1.11`, `SV2.20`). Point
`FHIR_AXUM_SNOMED_RF2` at an extracted RF2 release directory and the server
loads its Snapshot at boot and serves, by `GET` on every mounted version:

| Route | Operation |
| --- | --- |
| `/{version}/CodeSystem/$lookup` | `system`, `code`, `version`, `property` |
| `/{version}/CodeSystem/$subsumes` | `system`, `codeA`, `codeB`, `version` |
| `/{version}/ValueSet/$expand` | `url` (an implicit value set: `?fhir_vs`, `isa/`, `refset`, `refset/`, `ecl/`), `filter`, `count`, `offset`, `activeOnly`, `includeDesignations` |

```sh
export FHIR_AXUM_SNOMED_RF2=/path/to/SnomedCT_InternationalRF2_PRODUCTION_20240101T120000Z
# Optional: the release's version URI. A requested version must equal it.
export FHIR_AXUM_SNOMED_VERSION=http://snomed.info/sct/900000000000207008/version/20240101
# Optional: the language refset used for display (here US English).
export FHIR_AXUM_SNOMED_LANGUAGE_REFSET=900000000000509007
```

The semantics are the [`snomed-fhir`](https://crates.io/crates/snomed-fhir)
crate's; this server translates HTTP to it. A release that will not load, or
loads no concepts, stops the boot. Any other parameter is refused by name.
`normalForm` is not served, and neither is `POST` with a `Parameters` body.
A full International Edition is held in memory, which takes several GB. The
release is licensed content that whoever deploys the server supplies; none
ships here.

## Authentication

**PASETO v4.public, required.** There is no unauthenticated mode.

```sh
# 32-byte Ed25519 public key, hex. The issuer signs; this service only verifies.
export FHIR_AXUM_PASETO_PUBLIC_KEY=<64 hex chars>
# Or mount it from a file (e.g. a Podman secret mount):
# export FHIR_AXUM_PASETO_PUBLIC_KEY_FILE=/run/secrets/paseto_public_key
# Accept only tokens made for this server:
export FHIR_AXUM_PASETO_AUDIENCE=https://fhir.example.org
# Optional: accept only one issuer.
export FHIR_AXUM_PASETO_ISSUER=https://issuer.example.org
```

Set `FHIR_AXUM_PASETO_AUDIENCE` to a value that names this server, and have the
issuer put it in each token's `aud` claim. Without it the `aud` claim is not
looked at, so a token made for another service that the same key signs is
accepted here, and `start` logs a warning. With
`FHIR_AXUM_PASETO_ISSUER` set, a token's `iss` claim must match it. A token
that lacks a claim the server expects is refused.

Connection strings, Oracle passwords, PASETO public keys, and audit-chain HMAC
keys can all be supplied via `*_FILE` secret mounts instead of environment
variables (`FHIR_AXUM_PG_DSN_FILE`, `FHIR_AXUM_MYSQL_DSN_FILE`,
`FHIR_AXUM_MARIADB_DSN_FILE`, `FHIR_AXUM_MSSQL_DSN_FILE`,
`FHIR_AXUM_ORACLE_R{3,4,5}_PASSWORD_FILE`, `FHIR_AXUM_ORACLE_CONNECT_FILE`,
`FHIR_AXUM_PASETO_PUBLIC_KEY_FILE`, `FHIR_AXUM_PASETO_PUBLIC_KEYS_RETIRED_FILE`,
and `<PREFIX>_CHAIN_KEY_FILE` / `<PREFIX>_CHAIN_KEYS_RETIRED_FILES` with
`id=/path` entries). Setting both an environment variable and its `_FILE`
counterpart stops startup. On Unix, secret files readable by group or other are
refused (`chmod 400` or `600`).

The process **refuses to boot** without it — absent, empty, non-hex, or the
wrong length all stop startup. Every request must carry `Authorization: Bearer
v4.public.…`; missing, malformed, tampered or expired is `401` before any
handler runs. The `sub` claim becomes the audit actor, recorded as
`paseto:v4.public` (`PR12.9`).

### There is no header fallback

An earlier revision accepted `x-fhir-axum-principal` when no key was
configured. It is gone, for two reasons.

Two modes meant the unsafe one was the default: a deployment that forgot the
variable ran unauthenticated while looking configured, and the only signal was
a log line at boot.

And it never satisfied `PR12.2`, which says a principal header is trusted *only*
when the request arrives from a configured trusted proxy. This service had no
proxy allowlist — it could not tell a perimeter-set header from a client-set
one, so under `PR12.2` the header should have been ignored rather than honoured.
A signature it can verify itself is a property of the request rather than an
assumption about the network.

There is likewise no mode that checks a token when present and shrugs when
absent: that accepts an unauthenticated request whenever the caller omits the
header, which is the same as not checking.

### Why PASETO rather than JWT

A JWT names its own algorithm in a field the attacker also controls, which is
the root of the `alg: none` and RS256→HS256 confusion families. PASETO fixes the
algorithm per version: a `v4.public` token is Ed25519 and cannot claim to be
anything else.

### Why v4.public rather than v4.local

`v4.local` is symmetric — verifying and minting use the same key, so every
instance that checks credentials could also issue them, and one read of the
configuration would be enough to impersonate any principal. `v4.public` is
asymmetric: this service holds only the public half and **cannot mint a token
at all**.

### What this does not change

**Authorization** — scopes, compartments, consent — is still your deployment's.
This establishes *who*, not *what they may do*. The storage crates still do not
authenticate; that boundary is unmoved, and this is the layer §12 always
expected to hold it.

## Endpoints

| | |
|---|---|
| `GET /{version}/metadata` | CapabilityStatement |
| `GET /{version}/{type}` | search |
| `POST /{version}/{type}` | create (server assigns the id) |
| `GET /{version}/{type}/{id}` | read |
| `PUT /{version}/{type}/{id}` | update, honouring `If-Match` |
| `DELETE /{version}/{type}/{id}` | delete, honouring `If-Match` (`SV2.5a`) |
| `GET /{version}/{type}/{id}/_history` | history |
| `GET /{version}/{type}/{id}/_history/{vid}` | vread |
| `GET /{version}/{type}/_history` | type-level history (`SV2.17`) |
| `GET /{version}/_history` | system-level history (`SV2.17`) |

Search accepts `_count`, `_offset`, and `_total`; everything else is treated as
a search parameter. `If-Match` takes a weak ETag (`W/"3"`); a header that is
present but unparseable is an error rather than being ignored, because a client
asking for optimistic concurrency and not getting it is worse than one told no.
For the same reason create and conditional delete, which cannot check it, refuse
the header (`SV2.5b`). A `PUT` with `If-None-Match: *` creates, and answers
`412` where the resource exists (`SV2.22`). A search that has more matches than the page carries a
`next` link, relative to the service base (`SV2.12a`).

Reads are recorded in the store's disclosure log — "who looked at this patient"
is usually the first question an audit asks, and reads are where it is easiest
to forget. By default disclosure logging fails closed (`PR12.5`, `SV3.12`): if
the access record cannot be written, the request returns `503` with an
`OperationOutcome` and no stored content, unless `FHIR_AXUM_DISCLOSURE_FAIL_OPEN=true`
is explicitly configured at boot.

Each resource that a search, a history or an export file returns has its own
record, so that the store's `access_log_for(type, id)` finds everyone who was
shown it, not only those who read it by id (`SV3.12`). A search of 1,000
matches therefore writes 1,001 rows: allow for that in the size of the log.

`{version}` is `r3`, `r4`, or `r5`. Responses are `application/fhir+json` —
plain `application/json` is wrong enough that conformance tooling rejects it —
and carry a weak `ETag`, weak because two representations of one version may
differ in whitespace.

Errors are `OperationOutcome`. Their text describes the *request*, never
storage, so it can be returned verbatim without leaking schema names or stored
values; anything else is logged and answered with a generic 500.

## Status

SQLite by default; PostgreSQL by configuration (`SV1.10`). Read, vread,
conditional read (`If-None-Match` → `304`, `SV2.22`), create, update, delete
(including `If-Match`, `SV2.5a`), search (including `_include`/`_revinclude`,
`SV2.16`), history at instance, type and system level (`SV2.17`, `SV2.17a`),
conditional create (`SV2.14`), conditional delete (`SV2.19`), system-level
`$export` (`SV2.15`), and optional SNOMED CT® terminology operations (`SV2.20`)
work and have been exercised end to end against a real database. (Until
2026-08-10 this
paragraph still listed conditional create as unimplemented — stale since
2026-08-07; until 2026-09-03 it listed conditional delete as
unimplemented too — stale the same day it was written, since the store
capability already existed and only the route was missing.) Not
implemented: HTTP `POST /{version}` `transaction` and `batch` Bundle dispatch
— the system endpoint refuses those explicitly with `501` (`SV2.18`).

`FHIR_AXUM_BACKEND` mounts another database instead, with the same HTTP surface
(`SV1.10`). Put that engine's map files in `FHIR_AXUM_ASSETS`.

| `FHIR_AXUM_BACKEND` | Connection |
| --- | --- |
| `postgresql` | `FHIR_AXUM_PG_DSN="host=db user=fhir password=… dbname=fhir"` |
| `mysql` | `FHIR_AXUM_MYSQL_DSN=mysql://fhir:…@db:3306/` |
| `mariadb` | `FHIR_AXUM_MARIADB_DSN=mysql://fhir:…@db:3306/` |
| `mssql` | `FHIR_AXUM_MSSQL_DSN="server=tcp:db,1433;user=fhir;password=…;database=fhir"` |
| `oracle` | `FHIR_AXUM_ORACLE_CONNECT=db:1521/FHIR`, and `FHIR_AXUM_ORACLE_R5_PASSWORD` for user `R5` (also `R3`, `R4`: `FHIR_AXUM_ORACLE_R3_PASSWORD`, `FHIR_AXUM_ORACLE_R4_PASSWORD`) |

MySQL, MariaDB, SQL Server and Oracle can be used since 0.6.0. Oracle needs Oracle
Instant Client, and encrypts the connection only if you configure it to.

`serde_json` is built with `arbitrary_precision`, and that is not a preference:
without it a FHIR `decimal` of `9.60` is parsed into an `f64` and handed back as
`9.6`, destroying on the way out the precision the storage layer works hard to
preserve.

## Tests

`cargo test` runs the endpoint suite against a real SQLite database, installed
through the library the same way an operator would. There is no mock store: the
interesting behaviour is exactly the translation between the store's
distinctions and HTTP's, and a mock would assert that the test author
understands those rather than that the code does.

The suite reads relmap assets from `../fhir-sqlite/crates/fhir-sqlite-map/assets`
in the monorepo checkout. SQLite and the five server backends share the R5
requests in `tests/requests/backend_contract.rs`. They check search matches,
reconstruction and version history, including both versions of an amended
Observation after deletion.

**Use a disposable server.** The live test drops and recreates the R5
schema. From `fhir-axum/`, the following runs the MySQL case and checks
that the service recovers after losing its database connection.

```sh
../fhir-mysql/scripts/db.sh up
eval "$(../fhir-mysql/scripts/db.sh dsn)"
FHIR_AXUM_TEST_BACKEND=mysql cargo test --locked --test live_backend -- --ignored --nocapture
../fhir-mysql/scripts/db.sh down
```

## Settings and startup

This crate was `fhir-loco`, built on Loco, until 2026-12-06. It is now plain
Axum with [`axa`](https://crates.io/crates/axa). `src/app.rs` reads in the
order things happen: settings, startup checks (`prepare`), router, serve.

Behind a proxy, set `FHIR_AXUM_BASE_URL` to the URL clients use, such as
`https://fhir.example.org/api`: `Location`, `fullUrl` and the addresses an
export gives out are built from it (`SV2.21a`, `SV2.15`). Set `FHIR_SQLITE_CHAIN_KEY` (hex), or the same with your engine's name, to sign the history (`M3.16b`); the start logs a warning when no key is set.

There are no configuration files. `APP_ENV` names the environment, and a release
build without it is production. `fhir_axum-cli check` validates listener settings,
the authentication key, backend selection, configured chain keys, limits and
admin address, and that `FHIR_AXUM_ASSETS` is a directory. It prints the framework settings with secrets redacted. Opening
the database, loading terminology and binding sockets happen only at startup.
Defaults that matter: port 5150, loopback (`BINDING` changes
it; a non-loopback bind requires `FHIR_AXUM_TLS_TERMINATED_UPSTREAM=true`,
`SV3.11`), a 32 MB body limit, a 30 second request limit, 512 max concurrent
in-flight requests (`FHIR_AXUM_MAX_IN_FLIGHT`), no CORS, no compression. This
service speaks plain HTTP; the fronting TLS-terminating proxy — and any TLS hop
behind it — should offer hybrid key exchange `X25519MLKEM768` for post-quantum
transport protection (see [`../doc/post-quantum-cryptography.md`](../doc/post-quantum-cryptography.md)).

Health is on the admin listener only (`FHIR_AXUM_ADMIN_BIND`), so `axa`'s
`health` command and `/_health/*` routes are not used.

Moving from `fhir-loco`: rename every `FHIR_LOCO_*` variable to `FHIR_AXUM_*`
(the server refuses to start while an old one is set), replace `LOCO_ENV` with
`APP_ENV`, and see [CHANGELOG.md](CHANGELOG.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
