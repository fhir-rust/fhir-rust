# Install

These are **libraries**. There is no CLI and no server crate in any database
port (`C0.17`, `C0.18`) — you add a crate to a Rust project and call it. The one
exception is [`fhir-axum`](fhir-axum/), a separate crate that mounts a FHIR® REST
API over a store; it is a binary you run.

The crates are published on crates.io. Nothing needs to be built from source,
and no FHIR specification package needs downloading: the relational maps are
compiled into the map crates.

## Install the `fhir` command

The command-line tool for fake FHIR data (`fhir fake`), if that is all you want:

```sh
# macOS or Linux with Homebrew
brew tap fhir-rust/tap
brew install fhir

# Windows with winget
winget install fhir

# Windows with Chocolatey
choco install fhir

# anywhere with Rust
cargo install fhir-cli
```

**winget:** the package, `fhir-rust.fhir`, starts with `fhir-cli` 0.3.0 and is
there only once Microsoft has accepted it. If `winget install fhir` finds
nothing, use `cargo install`, or unpack `fhir.exe` from the Windows zip (x64 or
Arm64) on the
[release page](https://github.com/fhir-rust/fhir-rust/releases?q=fhir-cli).
If it finds more than one package, use `winget install --id fhir-rust.fhir -e`.

**`cargo install fhir-cli` needs a lot of memory:** the compiler takes up to 19 GB
for one FHIR® release model, and several compile at once. With less, compile one at
a time and for size, which takes about 15 GB:

```sh
CARGO_PROFILE_RELEASE_OPT_LEVEL=s cargo install fhir-cli --jobs 1
```

**Chocolatey:** the `fhir` package is built by `scripts/release-choco.py` and
published via `.github/workflows/fhir-cli-choco.yml` to the Chocolatey Community
Repository (`choco install fhir`, supporting Windows x64 and Arm64). The published
0.3.0 package installs the x64 program on Arm64 too, which Windows runs by
emulation.

**Scoop:** not available yet. `scripts/release-scoop.py` and
`.github/workflows/fhir-cli-scoop.yml` are ready to write and publish the
manifest, but the bucket, `fhir-rust/scoop-bucket`, does not exist. On Windows,
use winget, Chocolatey or `cargo install`.

To update: `brew upgrade fhir`, `winget upgrade fhir-rust.fhir`,
`choco upgrade fhir`,
`sudo apt update && sudo apt install --only-upgrade fhir`,
or `cargo install fhir-cli` again.

On Debian or Ubuntu (amd64 or arm64), add the project's signed repository once
(DEB822 `.sources` format):

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://fhir-rust.github.io/apt/fhir.asc | sudo tee /etc/apt/keyrings/fhir.asc >/dev/null
sudo chmod 644 /etc/apt/keyrings/fhir.asc
cat <<SOURCES | sudo tee /etc/apt/sources.list.d/fhir.sources >/dev/null
Types: deb
URIs: https://fhir-rust.github.io/apt
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/fhir.asc
SOURCES
sudo apt update
sudo apt install fhir
```

Existing `deb [signed-by=/etc/apt/keyrings/fhir.asc] https://fhir-rust.github.io/apt stable main`
entries in `/etc/apt/sources.list.d/fhir.list` continue to work as well.

The signing key's fingerprint is
`82BF 111F 4470 42D1 4B08  AF68 D272 4C1A 0E31 53FD`.

Cross-platform archives and standalone shell / PowerShell installers are also
configured via [`cargo-dist`](https://axodotdev.github.io/cargo-dist)
(`dist-workspace.toml` and `.github/workflows/release.yml`, `v0.33.1`), attaching
`fhir-cli-installer.sh` and `fhir-cli-installer.ps1` starting with the next
`fhir-cli-v*` release (or once `release.yml` is dispatched).

## Requirements

| | |
| --- | --- |
| Rust | **1.99**, every crate in the repository alike. The policy is current-minus-two (`RV1.1`) |
| Edition | 2024 |
| A database | only for the ports, and only the one you pick — see the table below |

`fhir-sqlite` needs no server at all, so it is the shortest path to a working
store.

## Pick a database

| Port | Engine | Declared floor | Conformance level |
| --- | --- | --- | --- |
| `fhir-postgresql` | PostgreSQL | 19 | **Reference** — full store, full test suite |
| `fhir-sqlite` | SQLite | 3.35+ | Store — embeddable, no server |
| `fhir-mysql` | MySQL | 8.4 | Store |
| `fhir-mariadb` | MariaDB | 11.4 | Store |
| `fhir-mssql` | SQL Server | 2019+ | Store — see the advisory note below |
| `fhir-oracle` | Oracle Database | 12.2+ | Store — snapshot reads verified on Oracle 26ai Free |

Read [`doc/choosing-an-engine.md`](doc/choosing-an-engine.md) before deciding,
and the [conformance matrix](spec/databases/conformance-matrix.md) before
relying on any of it. The levels are what has been *verified for that port*, not
what its code contains.

> **`fhir-mssql` carried a known advisory risk, since resolved.** Four TLS
> advisories reached the shipping `fhir-mssql-store` through its driver
> stack, recorded as **F-67**. The project accepted the risk formally on
> 2026-08-28 after investigating and pricing a driver replacement and
> finding none viable (see `M14.34` in
> `fhir-mssql/spec/14-mssql-dialect.md`), then resolved it outright the next
> day by switching the driver from `tiberius` to `mssql`, a fork maintained
> to carry the fixes forward. **F-67 is closed** — run `cargo audit`
> yourself to confirm current status before depending on any port.

## Install a store

Each port ships three crates. You normally need two:

```toml
[dependencies]
fhir-sqlite-map   = "0.9"   # the relational map, compiled in
fhir-sqlite-store = "0.9"   # the store: put/get/delete/history/search/audit
tokio      = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
```

Substitute the engine name for any other port — `fhir-postgresql-map` and
`fhir-postgresql-store`, `fhir-oracle-map` and `fhir-oracle-store`, and so on.
The third crate, `fhir-<engine>-gen`, is the schema generator; you need it only
if you are regenerating assets from FHIR specification packages.

### FHIR versions

R5 is on by default. Add the others as features, on **both** crates:

```toml
fhir-sqlite-map   = { version = "0.9", features = ["r3", "r4"] }
fhir-sqlite-store = { version = "0.9", features = ["r3", "r4"] }
```

## Use it

```rust
use std::sync::Arc;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::{Audit, sqlite::SqliteStore};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let map = Arc::new(RelMap::bundled("r5")?);

    let store = SqliteStore::open("clinic.sqlite", map).await?;
    store.init("r5-baseline").await?;        // ~7,500 tables, one transaction

    let patient = serde_json::json!({
        "resourceType": "Patient",
        "id": "example",
        "name": [{ "family": "Ærø", "given": ["Anna"] }],
        "birthDate": "1974-12"               // a partial date, preserved verbatim
    });

    store.put(&patient, &Audit::cli()).await?;

    let back = store.get("Patient", "example").await?.unwrap();
    assert_eq!(back, patient);               // losslessly, including "1974-12"

    let hits = store.search("Patient", &[("name".into(), "aero".into())], 50, 0).await?;
    println!("{hits:?}");
    Ok(())
}
```

`store.init` creates the schema — 7,520 tables for R5 — in one transaction. It
takes seconds, not minutes, and you do it once per database.

Then query it as the relational schema it is:

```sql
SELECT n.family, count(o.id) AS observations
  FROM patient p
  JOIN patient_name n ON n.rid = p.id AND n.ords = '{1}'
  LEFT JOIN observation o
    ON o.subject_ref_type = 'Patient' AND o.subject_ref_id = p.id
 GROUP BY n.family
 ORDER BY observations DESC;
```

## Connecting to a server engine

The five server ports take a DSN rather than a file path. Each port's
`README.md` documents its connection type and options; the shapes differ because
the drivers do.

**Transport is encrypted by default and this is deliberate** — the connection
carries PHI (`O10.7`). On PostgreSQL, `PGSSLMODE` defaults to a verifying
`Require`; set `PGSSLMODE=prefer` to relax it and `PGSSLROOTCERT` for a private
CA. Other ports have equivalent knobs in their annexes.

## Install the `fhir` crate

[`fhir/`](fhir/) is independent of all of the above: FHIR as Rust types, no
database, no I/O.

```toml
[dependencies]
fhir = { version = "6", features = ["r5"] }   # or r2, r3, r4, r4b, r6
```

The same crate can also pull in the rest of the project, each part behind a
feature that is off by default:

```toml
[dependencies]
fhir = { version = "6", features = ["fake", "sqlite"] }
# also: postgresql, mysql, mariadb, mssql, oracle, server
```

The database and `server` features are outside `fhir`'s semver promise
(`fhir/spec/12-fhir-releases.md`, `R12.20`).

The database ports do **not** depend on it: they shred `serde_json::Value`
against a generated relational map rather than against Rust types.

## Install the HTTP surface

[`fhir-axum`](fhir-axum/) is a FHIR RESTful API server on Axum, Axa, Tokio and
Hyper, over any of the six databases (`FHIR_AXUM_BACKEND`, SQLite by default):

```sh
# anywhere with Rust
cargo install fhir-axum
```

**Debian and Ubuntu:** a `fhir-axum` package is not available yet. The apt
repository above holds only `fhir`.

Once published, the `fhir-axum` Debian package installs
`/usr/bin/fhir_axum-cli` and `/usr/bin/fhir_axum-init`, plus all 18 relational map files (`r3`, `r4`, and
`r5` for all six engines) in `/usr/share/fhir-axum/assets` (set
`FHIR_AXUM_ASSETS=/usr/share/fhir-axum/assets`). Local builds produced with
`bin/cargo-dist-apt` link against `glibc` (`libc6`). The static `musl` archives
from `.github/workflows/fhir-axum-release.yml` (repackaged by
`scripts/release-apt.py`) have no dynamic library loading, so
`FHIR_AXUM_BACKEND=oracle` (which loads Oracle Instant Client via `dlopen`)
requires a `glibc` build — either `cargo-dist-apt`, `cargo install fhir-axum`,
or [`containers/base/`](containers/base/README.md).

Its endpoints, configuration and status-code behaviour are specified in
[`fhir-axum/spec/`](fhir-axum/spec/index.md) (`SV1.x`–`SV4.x`). Note `SV3.11`:
a non-loopback plaintext bind refuses to boot without an explicit
acknowledgement from the deployment.

Cross-platform archives and standalone shell / PowerShell installers
(`fhir-axum-installer.sh`, `fhir-axum-installer.ps1`) are configured via
`cargo-dist` (`dist-workspace.toml` and `.github/workflows/release.yml`,
`v0.33.1`), attaching starting with the next `fhir-axum-v*` release (or once
`release.yml` is dispatched).

## Build from source

```sh
git clone https://github.com/fhir-rust/fhir-rust.git
cd fhir-rust
cargo build --all-targets      # inside any one family's directory
cargo test                     # unit and integration tests, no database needed
```

Each workspace is independent; there is no root workspace spanning all four
families.

To run the tests that need a real engine, each port ships a container script
that pins the same digest-pinned image CI uses and binds local ports to
`127.0.0.1`, so a green local run and a green CI run mean the same thing:

```sh
cd fhir-postgresql
scripts/db.sh up        # start the container and wait until it answers
scripts/db.sh corpus    # lay out the FHIR example corpus the tests need
scripts/db.sh test      # run the live suite against it
scripts/db.sh down      # stop and remove it
```

Podman by default, Docker if that is what is installed. `fhir-sqlite` has one
too (Fedora 43 with pinned `sqlite3`), though it needs no server. To build and
run `fhir-axum` in a rootless Podman `FROM scratch` container, see
[`doc/containerization-with-podman.md`](doc/containerization-with-podman.md).

Before touching any file that is shared across all six ports — `shred.rs`,
`reconstruct.rs`, `fold.rs`, `canon.rs`, and everything under `gen/` — run the
gate that keeps them identical:

```sh
./scripts/check-shared-core.sh          # --diff to see what moved
```

[`AGENTS.md`](AGENTS.md) explains why that matters and what else does.

## Verify what you installed

```sh
cargo audit                              # known advisories; F-67 above is closed, but check for new ones
./scripts/check-published-match.sh       # every crate's source version vs crates.io
```

Documentation for every published crate is on
[docs.rs](https://docs.rs/fhir-sqlite-store).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
