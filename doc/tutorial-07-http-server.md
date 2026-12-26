# Tutorial 7 — your first request over HTTP

Tutorials 1 to 5 call the library. This one puts the server in front of the
same database: [`fhir-axum`](../fhir-axum/), a FHIR® RESTful API over a store.
You need about ten minutes, the database from
[tutorial 1](tutorial-01-getting-started.md), and a checkout of this
repository.

Three things differ from most "hello world" servers, and each is deliberate:

- **There is no unauthenticated mode.** The server refuses to boot without a
  verifying key, and every request needs a signed token (`SV3.2`).
- **The server cannot issue a token.** It holds only the public half of a key
  pair. You mint tokens elsewhere; here, with a twelve-line program.
- **The server does not install a schema.** A version is mounted only if the
  library already installed it. Tutorial 1 did that.

Normative reference: [`fhir-axum/spec`](../fhir-axum/spec/index.md).

## 1. A key pair and a token

In the `first-store` project from tutorial 1, add one dependency:

```toml
pasetors = { version = "0.9", default-features = false, features = ["v4", "std"] }
```

and one file, `src/bin/mint.rs`:

<!-- not compiled: needs the `pasetors` dependency above, which the documentation check does not carry. Run as written on 2026-12-10. -->
```rust,ignore
use pasetors::claims::Claims;
use pasetors::keys::{AsymmetricKeyPair, Generate};
use pasetors::version4::V4;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pair = AsymmetricKeyPair::<V4>::generate()?;
    let mut claims = Claims::new()?; // expires one hour from now
    claims.subject("dr.jones@clinic.example")?;
    let token = pasetors::version4::PublicToken::sign(&pair.secret, &claims.to_string()?, None, None)?;
    let key: String = pair.public.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    println!("export FHIR_AXUM_PASETO_PUBLIC_KEY={key}");
    println!("export TOKEN={token}");
    Ok(())
}
```

```sh
cargo run --bin mint > token.env
source token.env
```

The secret key is never printed and is gone when the program exits, so this
token is the only one that key will ever sign. That is fine for a tutorial and
is not how a deployment issues credentials: there, an identity service holds
the secret key and the server is given the public one.

The `sub` claim is who the server will say did things.

## 2. Start the server

From the root of the repository checkout, in the shell where you sourced
`token.env`:

```sh
export FHIR_AXUM_DB=/path/to/first-store/clinic.sqlite
export FHIR_AXUM_ASSETS=fhir-sqlite/crates/fhir-sqlite-map/assets
cargo run --manifest-path fhir-axum/Cargo.toml --bin fhir_axum-cli -- start
```

`FHIR_AXUM_DB` is the main file tutorial 1 opened, not `clinic-r5.sqlite`
beside it. The first build takes a few minutes. Then, after some seconds spent
looking for each FHIR version (most of a minute in this debug build; about
1.5 s with `--release`):

```text
INFO fhir_axum::app: authentication: PASETO v4.public required on every request
INFO fhir_axum::store: schema not installed; not mounting version="r3"
INFO fhir_axum::store: schema not installed; not mounting version="r4"
WARN fhir_axum::store: no chain key is set: history is unsigned, so whoever can write the database can rewrite it unnoticed (M3.16b) version="r5"
INFO fhir_axum::app: FHIR stores mounted backend=sqlite versions=["r5"]
INFO axa::server: listening address="127.0.0.1:5150"
```

The warning is about the hash chain of [tutorial 5](tutorial-05-history-and-audit.md):
a deployment sets `FHIR_SQLITE_CHAIN_KEY`; this tutorial does without.

It listens on loopback only. Binding anywhere else is refused unless you state
that a TLS-terminating proxy is in front (`SV3.11`); the server speaks plain
HTTP and is not meant to face a network by itself.

## 3. Read what tutorial 1 wrote

In a second shell, after `source token.env` again:

```sh
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5150/r5/Patient/example
```

```json
{"resourceType":"Patient","id":"example","active":false,"name":[{"family":"Ærø","given":["Anna","Marie"]}],"birthDate":"1974-12","meta":{"versionId":"2","lastUpdated":"2026-12-23T11:52:02.202057Z"}}
```

Version 2, because tutorial 1 wrote it twice; 4 if you ran tutorial 1 twice.
Without the header:

```sh
curl -s -i http://127.0.0.1:5150/r5/Patient/example
```

```text
HTTP/1.1 401 Unauthorized

{"resourceType":"OperationOutcome","issue":[{"severity":"error","code":"login","diagnostics":"a bearer token is required"}]}
```

Every refusal is an `OperationOutcome` (`SV2.6`), including the ones a
framework would normally answer itself.

## 4. Create, search, history

```sh
curl -s -i -X POST \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/fhir+json" \
  -d '{"resourceType":"Patient","name":[{"family":"Muñoz"}],"birthDate":"1980-03-02"}' \
  http://127.0.0.1:5150/r5/Patient
```

```text
HTTP/1.1 201 Created
content-type: application/fhir+json
etag: W/"1"
location: http://127.0.0.1:5150/r5/Patient/f021a470-2423-455d-8a80-590ec5836ca3/_history/1
```

The server assigned the id; yours will differ. `Location` names the version just
written. Behind a proxy, set `FHIR_AXUM_BASE_URL` to the URL clients use
(`SV2.21a`). Search folds accents as the
library does, so `munoz` finds `Muñoz`:

```sh
curl -s -H "Authorization: Bearer $TOKEN" \
  "http://127.0.0.1:5150/r5/Patient?name=munoz&_total=accurate"
```

The answer is a `searchset` Bundle with `"total":1`. A parameter the server
does not know is refused, not ignored (`SV2.13`):

```sh
curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:5150/r5/Patient?nonsense=x"
```

```json
{"resourceType":"OperationOutcome","issue":[{"severity":"error","code":"not-supported","diagnostics":"unsupported search parameter \"nonsense\""}]}
```

History, newest first:

```sh
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5150/r5/Patient/example/_history
```

A `history` Bundle with one entry per version, here 2 and 1.

## 5. What the server recorded about you

Stop here and look at the database, because this is what the server is for.

```sh
sqlite3 /path/to/first-store/clinic-r5.sqlite \
  "SELECT interaction, rtype, id, actor, outcome FROM fhir_sqlite_access_log ORDER BY ts;"
```

```text
read|Patient|example|dr.jones@clinic.example|ok
unauthenticated|Patient|example|unauthenticated|rejected
search|Patient||dr.jones@clinic.example|ok
history|Patient|example|dr.jones@clinic.example|ok
```

Every read is there, with the `sub` of the token that made it, and so is the
request that was turned away. The library does not log reads by itself
([tutorial 5](tutorial-05-history-and-audit.md)); the server does, before it
answers, and refuses the read if the record cannot be written (`SV3.12`).

The write is attributed the same way, in the history row:

```sh
sqlite3 /path/to/first-store/clinic-r5.sqlite \
  "SELECT version_id, op, actor, actor_source FROM patient_history ORDER BY rowid DESC LIMIT 1;"
```

```text
1|C|dr.jones@clinic.example|paseto:v4.public
```

## What this is not

- **Authorization.** The token says who, and the server records it. Nothing
  here decides what that person may read. The server issues `401` and never a
  role-based `403`; scopes, compartments and consent are your deployment's.
- **TLS.** Put a TLS-terminating proxy in front before this leaves loopback.
- **Transactions over HTTP.** `POST /r5` with a `transaction` or `batch`
  Bundle is answered `501` (`SV2.18`).
- **The other engines.** This page uses SQLite. `FHIR_AXUM_BACKEND` selects
  PostgreSQL, MySQL, MariaDB, SQL Server or Oracle instead; the
  [server's README](../fhir-axum/README.md) lists the settings.

## What was run

Every command on this page was run on 2026-12-10 against `fhir-axum` 0.4.3 and
the `fhir-sqlite` 0.6.12 database tutorial 1 leaves behind, and the output
shown is what came back, with response headers trimmed to the ones discussed.
The server's start, the first read and the create were run again on 2026-12-23
with `fhir-axum` 0.5.0 and `fhir-sqlite` 0.7.0, and show that output.
The PostgreSQL backend was not used.

Since 2026-12-11 `scripts/check-tutorial-server.sh` does the same in CI: it
takes `mint.rs` and the six `curl` commands from this page, runs them against
a server it starts, and compares the access log.

## Next

- [Implementation guides](implementation-guides.md), section 4: `If-Match`,
  conditional reads, and the settings a deployment needs
- [The trust boundary](trust-boundary.md) — what the library and the server
  each promise
- [`fhir-axum` README](../fhir-axum/README.md) — every endpoint and setting

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
