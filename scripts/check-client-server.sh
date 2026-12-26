#!/usr/bin/env bash
# Does the `fhir` crate's REST client work against a running fhir-axum?
#
# The client's own tests answer it from a mock, which can only repeat what its
# author expected a server to say. This starts the real server on a scratch
# SQLite database holding R4 and R5, and calls every client method on both.
#
# Asserted, per release: capabilities; create, conditional create, read, vread,
# update, If-Match (current and stale), search, paging over every page exactly
# once, delete; an OperationOutcome for a missing token, an unknown parameter, a
# deleted id and a refused id; and that a hostile id reads nothing else.
#
# Needs port 5150 free on loopback and curl.
#
#   scripts/check-client-server.sh          check
#   scripts/check-client-server.sh --keep   leave the scratch directory
set -euo pipefail

cd "$(dirname "$0")/.."
REPO="$PWD"
KEEP=0
[ "${1:-}" = "--keep" ] && KEEP=1

WORK="$(mktemp -d)"
SERVER=""
cleanup() {
  [ -n "$SERVER" ] && kill "$SERVER" 2>/dev/null || true
  if [ "$KEEP" = 1 ]; then echo "kept $WORK"; else rm -rf "$WORK"; fi
}
trap cleanup EXIT
mkdir -p "$WORK/src/bin"

fail() { echo "FAIL: $1" >&2; [ -n "${2:-}" ] && { echo "--- output" >&2; echo "$2" >&2; }; exit 1; }

if curl -s -o /dev/null -m 2 http://127.0.0.1:5150/; then
  fail "something is already listening on 127.0.0.1:5150"
fi

cat > "$WORK/Cargo.toml" <<EOF
[package]
name = "client-server"
version = "0.0.0"
edition = "2024"

[dependencies]
fhir = { path = "$REPO/fhir", default-features = false, features = ["r4", "r5", "client"] }
fhir-sqlite-map = { path = "$REPO/fhir-sqlite/crates/fhir-sqlite-map", features = ["r4", "r5"] }
fhir-sqlite-store = { path = "$REPO/fhir-sqlite/crates/fhir-sqlite-store", features = ["r4", "r5"] }
pasetors = { version = "0.9", default-features = false, features = ["v4", "std"] }
serde_json = "1"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }

[workspace]
EOF

# Installs both schemas and prints a key and a token for the server.
cat > "$WORK/src/bin/setup.rs" <<'EOF'
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use pasetors::claims::Claims;
use pasetors::keys::{AsymmetricKeyPair, Generate};
use pasetors::version4::V4;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = std::env::args().nth(1).ok_or("usage: setup <database>")?;
    for release in ["r4", "r5"] {
        let map = Arc::new(RelMap::bundled(release)?);
        SqliteStore::open(&db, map).await?.init("client-server").await?;
    }
    let pair = AsymmetricKeyPair::<V4>::generate()?;
    let mut claims = Claims::new()?;
    claims.subject("client-server-check")?;
    let token = pasetors::version4::PublicToken::sign(&pair.secret, &claims.to_string()?, None, None)?;
    let key: String = pair.public.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    println!("export FHIR_AXUM_PASETO_PUBLIC_KEY={key}");
    println!("export TOKEN={token}");
    Ok(())
}
EOF

cat > "$WORK/src/main.rs" <<'EOF'
use serde_json::json;
use std::collections::BTreeSet;

macro_rules! check_release {
    ($name:ident, $release:ident, $version:literal) => {
        async fn $name(token: String) {
            use fhir::$release::client::{Client, ClientError};
            use fhir::$release::resources::Patient;

            let base = concat!("http://127.0.0.1:5150/", stringify!($release));
            let client = Client::new(base).with_bearer_token(move || Some(token.clone()));
            let patient = |family: &str, active: bool| -> Patient {
                serde_json::from_value(json!({
                    "resourceType": "Patient",
                    "active": active,
                    "name": [{"family": family, "given": ["Anna"]}],
                    "birthDate": "1974-12",
                    "identifier": [{"system": "urn:check", "value": family}]
                }))
                .expect("a Patient")
            };
            let value = |r| serde_json::to_value::<fhir::$release::resources::Resource>(r).expect("json");
            // The status of an error the server explained with an OperationOutcome.
            let outcome = |what: &str, e: ClientError| -> u16 {
                match e {
                    ClientError::Outcome { status, .. } => status,
                    other => panic!("{what}: expected an OperationOutcome, got {other:?}"),
                }
            };

            let statement = client.capabilities().await.expect("capabilities");
            let statement = serde_json::to_value(&statement).expect("json");
            assert_eq!(statement["fhirVersion"], $version);

            // Create: the client gives the type; the server gives the id.
            let made = client
                .create_with_response("Patient", &patient("Ærø", true))
                .await
                .expect("create");
            assert_eq!(made.status, 201);
            let location = made.location.expect("a Location header");
            assert!(location.starts_with(base) && location.ends_with("/_history/1"), "{location}");
            let created = value(made.resource.expect("the representation asked for"));
            let id = created["id"].as_str().expect("an id").to_string();
            assert_eq!(created["name"][0]["family"], "Ærø");

            // Read, then update with the ETag the read gave.
            let (read, etag) = client.read_with_etag("Patient", &id).await.expect("read");
            assert_eq!(value(read), created);
            let etag = etag.expect("an ETag");
            let mut changed = patient("Ærø", false);
            changed.id = serde_json::from_value(json!(id)).expect("id");
            let updated = client
                .update_if_match("Patient", &id, &changed, &etag)
                .await
                .expect("update with the current ETag");
            let updated = value(updated);
            assert_eq!((&updated["active"], &updated["meta"]["versionId"]), (&json!(false), &json!("2")));
            let stale = client
                .update_if_match("Patient", &id, &changed, &etag)
                .await
                .expect_err("a stale ETag");
            assert_eq!(outcome("stale update", stale), 412);
            let stale = client.delete_if_match("Patient", &id, &etag).await.expect_err("a stale ETag");
            assert_eq!(outcome("stale delete", stale), 412);
            let third = client.update_with_response("Patient", &id, &changed).await.expect("update");
            assert_eq!(third.status, 200);

            // The first version is still there, as it was written.
            let first = value(client.vread("Patient", &id, "1").await.expect("vread"));
            assert_eq!(first, created);

            // A conditional create that matches writes nothing.
            let query = "identifier=urn:check|conditional";
            let one = client
                .create_conditional_with_response("Patient", &patient("conditional", true), query)
                .await
                .expect("no match: created");
            assert_eq!(one.status, 201);
            let again = client
                .create_conditional_with_response("Patient", &patient("conditional", true), query)
                .await
                .expect("one match: not created");
            assert_eq!(again.status, 200);
            let found = client.search("Patient", &[("identifier", "urn:check|conditional")]).await;
            assert_eq!(found.expect("search").iter_resources().count(), 1);

            // Paging visits every match once.
            let mut written = BTreeSet::new();
            for n in 0..23 {
                let family = format!("Paged{n:02}");
                let made = client.create("Patient", &patient(&family, true)).await.expect("create");
                written.insert(value(made)["id"].as_str().expect("id").to_string());
            }
            let pages = client
                .search_all("Patient", &[("family", "paged"), ("_count", "10")], 100)
                .await
                .expect("every page");
            assert_eq!(pages.len(), 3, "23 matches, 10 to a page");
            let seen: Vec<String> = pages
                .iter()
                .flat_map(|p| p.iter_resources())
                .map(|r| value(r)["id"].as_str().expect("id").to_string())
                .collect();
            assert_eq!(seen.len(), 23);
            assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), written);

            // Refusals carry an OperationOutcome the client can read.
            let e = client.search("Patient", &[("no-such-parameter", "x")]).await.expect_err("refused");
            assert_eq!(outcome("unknown parameter", e), 400);
            let e = Client::new(base).read("Patient", &id).await.expect_err("no token");
            assert_eq!(outcome("no token", e), 401);
            let e = client.read("Patient", "never-written").await.expect_err("absent");
            assert_eq!(outcome("absent id", e), 404);
            // An id is data: this must not read the Patient above.
            let hostile = format!("x/../{id}");
            let e = client.read("Patient", &hostile).await.expect_err("a hostile id");
            let status = outcome("hostile id", e);
            assert!((400..500).contains(&status), "{status}");

            client.delete("Patient", &id).await.expect("delete");
            let e = client.read("Patient", &id).await.expect_err("deleted");
            assert_eq!(outcome("deleted id", e), 410);
            println!("{}: every client method answered as expected", stringify!($release));
        }
    };
}

check_release!(check_r4, r4, "4.0.1");
check_release!(check_r5, r5, "5.0.0");

#[tokio::main]
async fn main() {
    let token = std::env::var("TOKEN").expect("TOKEN");
    check_r4(token.clone()).await;
    check_r5(token).await;
}
EOF

cd "$WORK"
cargo build -q --bins || fail "the check does not compile"
cargo run -q --bin setup -- "$WORK/clinic.sqlite" > token.env || fail "could not install the schemas"
# shellcheck disable=SC1091
source token.env

cd "$REPO"
cargo build -q --manifest-path fhir-axum/Cargo.toml --bin fhir_axum-cli
export FHIR_AXUM_DB="$WORK/clinic.sqlite"
export FHIR_AXUM_ASSETS=fhir-sqlite/crates/fhir-sqlite-map/assets
cargo run -q --manifest-path fhir-axum/Cargo.toml --bin fhir_axum-cli -- start > "$WORK/server.log" 2>&1 &
SERVER=$!
for _ in $(seq 1 90); do
  grep -q 'listening' "$WORK/server.log" && break
  kill -0 "$SERVER" 2>/dev/null || fail "the server exited before listening" "$(tail -20 "$WORK/server.log")"
  sleep 2
done
grep -q 'listening' "$WORK/server.log" || fail "the server was not listening after three minutes" "$(tail -20 "$WORK/server.log")"

(cd "$WORK" && cargo run -q --bin client-server) || fail "the client and the server disagree" "$(tail -20 "$WORK/server.log")"
echo "OK: the fhir client works against fhir-axum on R4 and R5."
