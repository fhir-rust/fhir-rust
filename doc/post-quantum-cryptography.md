# Post-quantum cryptography: inventory and status

What this repository uses cryptography for, what of it a large quantum computer
would break, and what has been done. The guidance it follows is
[`spec/post-quantum-cryptography/`](../spec/post-quantum-cryptography/index.md).

**This is not a claim that anything here is quantum-safe.** No cryptographer or
security officer has reviewed it. It records what was configured and what was
measured on 2026-12-04.

## Short answer

- Every TLS client in this repository now **prefers** the hybrid key exchange
  `X25519MLKEM768` (rustls, aws-lc-rs provider). Classical groups stay on offer,
  so an older server still connects, **without** post-quantum protection and
  without any error.
- Whether a connection is hybrid depends on **the other end** too. Check each
  one.
- Signatures (sign-in tokens, certificates, commits) are still classical.

## Connections

| Link | Code | Our end | The other end |
| --- | --- | --- | --- |
| Store to PostgreSQL | `fhir-postgresql-store` | Hybrid preferred | PostgreSQL 19, like 18, **does not offer it until set** (default `X25519:prime256v1`, checked on 19.0 2026-12-10): `ssl_groups = 'X25519MLKEM768:X25519:prime256v1'`, with OpenSSL 3.5 or later. Measured: against a server offering only the hybrid, the store completed a live round-trip; a store restricted to X25519 did not connect |
| Store to MySQL | `fhir-mysql-store` | Hybrid preferred | **Classical.** `mysql:8.4` (8.4.13, OpenSSL 3.5.8) refused both the hybrid and X25519 and accepted P-256 |
| Store to MariaDB | `fhir-mariadb-store` | Hybrid preferred | **Classical.** `mariadb:11.4` as tested links OpenSSL 3.0.13, which has no hybrid |
| Store to SQL Server | `fhir-mssql-store` | **Only with `Encrypt=strict`** (`M14.40`) | Not measured |
| Store to Oracle | `fhir-oracle-store` | Not ours: the Oracle client library encrypts | Not established |
| Store to SQLite | `fhir-sqlite-store` | No network link | |
| REST client to a FHIR® server | `fhir-core`, feature `client` | Hybrid preferred | The server's. Not measured |
| Caller to `fhir-axum` | none: it serves plain HTTP | | **The deployer's proxy** must offer the hybrid, and so must each hop behind it |

An application that installs its own rustls `CryptoProvider` before these crates
connect keeps it. If that provider is `ring`, there is no hybrid. An application
that links `ring` as well, and installs no provider, must now choose one with
`CryptoProvider::install_default`, or rustls panics where it builds a
configuration without one. `fhir-axum` links `ring` since 0.6.0, through the SQL
Server driver; every store in it names or installs aws-lc-rs, so none uses it.

Building these crates needs a C compiler (`aws-lc-sys`).

## Stored and signed values

| Use | Algorithm | Quantum risk | Names algorithm and key |
| --- | --- | --- | --- |
| History hash chain | SHA-256 and SHA3-256 | No change needed | Algorithm by column and checkpoint field |
| History row MAC, counter-signature | HMAC-SHA-256 | No change needed | Key id, **not the algorithm** (`<key-id>:<hex>`). A tag without a key id is not reported by the verifier (open in `tasks.md`) |
| Sign-in tokens to `fhir-axum` | PASETO v4.public (Ed25519), `pasetors` | **Forgeable once a machine exists.** Not retrospective | Version is in the token; the algorithm is fixed by the verifier. PASETO has no post-quantum version |
| Commit and tag signing | SSH Ed25519 (`MAINTAINERS.md`) | Later | |
| Data at rest, backups | The deployer's | The deployer's: check how keys are wrapped | |
| Package registry, CI, GitHub Pages | Theirs | Theirs | |

The data is health data, which must stay secret for a lifetime, so key exchange
is the urgent part: recorded traffic can be read later.

## Dependencies

[`scripts/check-crypto-inventory.sh`](../scripts/check-crypto-inventory.sh) fails
when a lockfile names a cryptographic crate that this table does not. It
recognises crates by a list of names and patterns, so a crate with an
unrevealing name would pass it. Every workspace but `fhir-mssql` bans `ring` in
its `deny.toml`, so `cargo deny check` fails if it enters a build.

| Crate | Why it is here |
| --- | --- |
| `rustls`, `tokio-rustls`, `hyper-rustls`, `tokio-postgres-rustls` | TLS |
| `aws-lc-rs`, `aws-lc-sys` | The TLS provider |
| `ring` | Built in `fhir-mssql` only: `mssql` enables it unconditionally, and does no key exchange with it once the store has installed aws-lc-rs. Other lockfiles list it as an unbuilt optional crate |
| `rustls-webpki`, `rustls-pki-types`, `rustls-native-certs`, `rustls-platform-verifier`, `rustls-platform-verifier-android`, `webpki-root-certs`, `webpki-roots` | Certificates and trust anchors |
| `openssl-probe`, `security-framework`, `security-framework-sys`, `schannel` | Reading the platform's trust store |
| `mysql_async`, `mssql`, `oracle`, `postgres-protocol`, `reqwest` | Drivers and the HTTP client that open connections |
| `libsqlite3-sys` | SQLite, built without encryption |
| `sha1`, `sha2`, `sha3`, `md-5`, `hmac`, `digest`, `keccak` | Hashes and MACs: the audit chain, and database password authentication |
| `subtle`, `zeroize`, `zeroize_derive`, `ctutils`, `cmov`, `crypto-common` | Constant-time comparison, key erasure, shared traits |
| `rand`, `rand_core`, `rand_chacha`, `chacha20`, `getrandom` | Randomness |
| `pasetors`, `ed25519-compact`, `ct-codecs`, `orion`, `fiat-crypto` | Token verification |
| `tls_codec`, `tls_codec_derive` | Encoding of TLS structures, a transitive dependency |

## What was not done

- No live handshake was measured for SQL Server, Oracle, or the REST client.
- The negotiated group is not recorded as a metric: no driver used here reports
  it.
- No composite or ML-DSA signature is accepted anywhere.
- The owner of each other end, and the date by which any is required, are the
  deploying organisation's to say.

## Checking a server

With OpenSSL 3.5 or later (`-starttls postgres` or `mysql` for a database):

```sh
openssl s_client -starttls postgres -connect db.example:5432 -tls1_3 -groups X25519MLKEM768 </dev/null 2>&1 | grep -i group
```

It prints `Negotiated TLS1.3 group: X25519MLKEM768`, or the handshake fails.

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
