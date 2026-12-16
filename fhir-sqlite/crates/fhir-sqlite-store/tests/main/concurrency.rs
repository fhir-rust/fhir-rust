//! Adversarial concurrency (spec T11.6), ported from the PostgreSQL suite.
//!
//! Needs no server and no environment variables: SQLite is bundled, so these
//! always run. That is the point — the inherited PostgreSQL suites self-skip
//! without a database, and a suite that skips is indistinguishable from one
//! that passes (T11.12).
//!
//! Each test corresponds to a defect a single-threaded suite cannot see:
//!
//! - **Torn reads (R4.5).** A read spans a base table and many child tables.
//!   Issued as separate statements, a concurrent write between them
//!   reconstructs a resource that never existed.
//! - **Conditional-create races.** Search-then-write lets two identical
//!   conditional creates both find nothing and both create — a patient entered
//!   twice.
//! - **Optimistic concurrency.** N writers presenting the same expected version
//!   must produce exactly one winner.
//! - **Version assignment (H5.4).** N racing writers must produce N distinct
//!   consecutive versions and a chain that still verifies.
//!
//! # One handle or two
//!
//! `SqliteStore` is one connection behind a mutex, so two tasks sharing one
//! handle are serialised by that mutex and can never interleave mid-read.
//! Testing torn reads through a single handle would therefore assert nothing —
//! it could not fail however broken the code was (T11.10).
//!
//! The tests that care about isolation open a **second handle on the same
//! file**, which is a second SQLite connection and an ordinary deployment
//! shape. There, WAL and whatever transaction the reader opens are the only
//! things standing between a reader and a half-applied write.

use std::sync::Arc;

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::{Audit, CondCreate, CondDelete, StoreError};
use serde_json::{Value, json};

fn relmap(version: &str) -> Option<Arc<RelMap>> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite-map/assets")
        .join(format!("fhir-sqlite-relmap-{version}.json.gz"));
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok().map(Arc::new)
}

/// A scratch directory under the workspace `target/`, not `TMPDIR`.
///
/// Matches the convention `sqlite_store.rs` established, and panics on a
/// duplicate name for the same reason: two tests sharing a directory silently
/// delete each other's database, and the collision surfaces as three unrelated
/// assertion failures rather than as itself.
fn scratch(name: &str) -> std::path::PathBuf {
    use std::sync::{Mutex, OnceLock};
    static TAKEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let taken = TAKEN.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    assert!(
        taken
            .lock()
            .expect("scratch registry")
            .insert(name.to_string()),
        "two tests both asked for the scratch name {name:?}; give each its own"
    );
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("conc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// An installed store, plus the path so a second handle can be opened on it.
async fn fresh(name: &str) -> Option<(Arc<SqliteStore>, std::path::PathBuf)> {
    let map = relmap("r5")?;
    let dir = scratch(name);
    let db = dir.join("fhir.sqlite");
    let store = SqliteStore::open(&db, map).await.expect("open");
    store.init("concurrency-checksum").await.expect("init");
    Some((Arc::new(store), db))
}

/// A second connection to the same database, as a separate process would have.
async fn second_handle(db: &std::path::Path) -> Arc<SqliteStore> {
    let map = relmap("r5").expect("relmap");
    Arc::new(
        SqliteStore::open(db, map)
            .await
            .expect("open second handle"),
    )
}

/// Every field encodes the same generation number, so an incoherent mix is
/// detectable without knowing which generation a reader should have seen.
fn patient(id: &str, n: usize) -> Value {
    json!({
        "resourceType": "Patient",
        "id": id,
        "active": n.is_multiple_of(2),
        "name": [{
            "family": format!("Family{n}"),
            "given": [format!("Given{n}"), format!("Middle{n}")]
        }],
        "telecom": [{"system": "phone", "value": format!("{n:06}")}]
    })
}

fn generation(p: &Value) -> Option<usize> {
    let family = p.pointer("/name/0/family")?.as_str()?;
    family.trim_start_matches("Family").parse().ok()
}

/// Assert every field of the resource came from one generation.
///
/// `family` lives on a child table (`patient_name`), `given` on a grandchild
/// (`patient_name_given`), `telecom` on another child, and `active` on the base
/// table — so a torn read shows up as a disagreement between them.
fn assert_coherent(p: &Value) {
    let n = generation(p).expect("family present and well-formed");
    let given = p.pointer("/name/0/given/0").and_then(Value::as_str);
    let middle = p.pointer("/name/0/given/1").and_then(Value::as_str);
    let phone = p.pointer("/telecom/0/value").and_then(Value::as_str);
    let active = p.get("active").and_then(Value::as_bool);
    assert_eq!(given, Some(format!("Given{n}").as_str()), "torn read: {p}");
    assert_eq!(
        middle,
        Some(format!("Middle{n}").as_str()),
        "torn read: {p}"
    );
    assert_eq!(phone, Some(format!("{n:06}").as_str()), "torn read: {p}");
    assert_eq!(active, Some(n.is_multiple_of(2)), "torn read: {p}");
}

/// R4.5 — a reader on its own connection must never observe a half-applied
/// write.
///
/// The reader uses a **second handle**, so the store's connection mutex is not
/// what makes this pass. If it passes, SQLite's isolation is doing the work; if
/// it fails, the read path is issuing independent statements outside any
/// transaction and R4.5 is unmet.
#[tokio::test]
async fn reads_never_tear_under_concurrent_writes() {
    let Some((store, db)) = fresh("torn").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    store
        .put(&patient("torn", 0), &Audit::cli())
        .await
        .expect("seed");

    let reader_store = second_handle(&db).await;

    // The first hosted run of this suite (2026-08-26) proved the previous
    // shape timing-sensitive: reader and writer were spawned side by side,
    // and on a slow runner the reader finished its fixed 600 iterations
    // before the writer committed anything, tripping the T11.12 guard below
    // with "only ever saw generation 1". The barrier and the done flag make
    // the overlap structural instead of probabilistic: the reader records
    // generation 1 before the writer may start, keeps reading until the
    // writer has finished, and reads once more after — so a working store
    // must show it at least two generations, on any scheduler.
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let writer = tokio::spawn({
        let store = store.clone();
        let barrier = barrier.clone();
        let done = done.clone();
        async move {
            barrier.wait().await;
            for n in 1..=150 {
                store
                    .put(&patient("torn", n), &Audit::cli())
                    .await
                    .expect("write");
            }
            done.store(true, std::sync::atomic::Ordering::Release);
        }
    });

    let reader = tokio::spawn({
        let barrier = barrier.clone();
        let done = done.clone();
        async move {
            let mut seen = 0usize;
            let mut generations = std::collections::HashSet::new();
            let mut read = |got: Option<Value>, seen: &mut usize| {
                if let Some(got) = got {
                    assert_coherent(&got);
                    generations.insert(generation(&got).expect("generation"));
                    *seen += 1;
                }
            };
            // One read before the writer is released: generation 1, always.
            read(
                reader_store.get("Patient", "torn").await.expect("read"),
                &mut seen,
            );
            barrier.wait().await;
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                read(
                    reader_store.get("Patient", "torn").await.expect("read"),
                    &mut seen,
                );
                tokio::task::yield_now().await;
            }
            // And one after it finished: generation 151, always.
            read(
                reader_store.get("Patient", "torn").await.expect("read"),
                &mut seen,
            );
            (seen, generations.len())
        }
    });

    writer.await.expect("writer");
    let (seen, distinct) = reader.await.expect("reader");

    // Without these the test passes trivially on a reader that never observed
    // anything, or one that only ever saw the seed row (T11.12).
    assert!(seen > 0, "the reader never saw the resource at all");
    assert!(
        distinct > 1,
        "the reader only ever saw generation {distinct}, so it never raced the \
         writer and this test proved nothing"
    );
}

/// `get_versioned` must return a body and the version it was read at — the
/// pair a caller turns into an `If-Match`. It used to be `get` followed by
/// `status`, two calls with the lock released between them, so a write
/// landing in the gap paired an older body with a newer version.
///
/// Generation `n` is written as version `n + 1` (the seed is generation 0,
/// version 1), so every read can check the pairing itself. A second handle,
/// as above, so the store's own mutex is not what makes it pass.
/// Mutation-verified: restoring `get` then `status` fails this with a version
/// ahead of its body.
#[tokio::test]
async fn get_versioned_pairs_a_body_with_its_own_version() {
    let Some((store, db)) = fresh("pairing").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    store
        .put(&patient("pair", 0), &Audit::cli())
        .await
        .expect("seed");
    let reader_store = second_handle(&db).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let writer = tokio::spawn({
        let store = store.clone();
        let barrier = barrier.clone();
        let done = done.clone();
        async move {
            barrier.wait().await;
            for n in 1..=150 {
                store
                    .put(&patient("pair", n), &Audit::cli())
                    .await
                    .expect("write");
            }
            done.store(true, std::sync::atomic::Ordering::Release);
        }
    });

    let reader = tokio::spawn({
        let barrier = barrier.clone();
        let done = done.clone();
        async move {
            let mut versions = std::collections::HashSet::new();
            let check = |got: Option<fhir_sqlite_store::Got>,
                         versions: &mut std::collections::HashSet<i64>| {
                let got = got.expect("the resource is never absent");
                let n = generation(&got.resource).expect("generation");
                let expected = i64::try_from(n).expect("fits") + 1;
                assert_eq!(
                    got.version_id, expected,
                    "body is generation {n} but was paired with version {}",
                    got.version_id
                );
                versions.insert(got.version_id);
            };
            check(
                reader_store
                    .get_versioned("Patient", "pair")
                    .await
                    .expect("read"),
                &mut versions,
            );
            barrier.wait().await;
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                check(
                    reader_store
                        .get_versioned("Patient", "pair")
                        .await
                        .expect("read"),
                    &mut versions,
                );
                tokio::task::yield_now().await;
            }
            check(
                reader_store
                    .get_versioned("Patient", "pair")
                    .await
                    .expect("read"),
                &mut versions,
            );
            versions.len()
        }
    });

    writer.await.expect("writer");
    let distinct = reader.await.expect("reader");
    assert!(
        distinct > 1,
        "the reader saw only one version, so it never raced the writer (T11.12)"
    );
}

/// Racing conditional creates must yield exactly one resource.
///
/// This is the race the `write_gate` exists for: a conditional create is a
/// search followed by a write, and SQLite's own single-writer lock does not
/// span the gap between them.
#[tokio::test]
async fn racing_conditional_creates_produce_one_resource() {
    let Some((store, _db)) = fresh("cond").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let criteria = vec![("identifier".to_string(), "urn:mrn|12345".to_string())];
    let resource = json!({
        "resourceType": "Patient",
        "identifier": [{"system": "urn:mrn", "value": "12345"}],
        "name": [{"family": "Race"}]
    });

    let racers: Vec<_> = (0..8)
        .map(|i| {
            let store = store.clone();
            let criteria = criteria.clone();
            let mut resource = resource.clone();
            resource["id"] = json!(format!("cond-{i}"));
            tokio::spawn(async move {
                store
                    .conditional_create_audited("Patient", &criteria, &resource, &Audit::cli())
                    .await
            })
        })
        .collect();

    let (mut created, mut existing) = (0, 0);
    for r in racers {
        match r.await.expect("join").expect("conditional create") {
            CondCreate::Created(_) => created += 1,
            CondCreate::Existing(_) => existing += 1,
            CondCreate::Multiple => panic!("criteria matched several resources"),
        }
    }
    assert_eq!(created, 1, "exactly one racer may create");
    assert_eq!(existing, 7, "the rest must find the winner");

    let all = store
        .search("Patient", &criteria, 100, 0)
        .await
        .expect("search");
    assert_eq!(
        all.len(),
        1,
        "the chart must hold one patient, not {}",
        all.len()
    );
}

/// N writers presenting the same expected version: exactly one wins.
#[tokio::test]
async fn racing_version_guarded_updates_have_one_winner() {
    let Some((store, _db)) = fresh("ifmatch").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let put = store
        .put(&patient("lock", 0), &Audit::cli())
        .await
        .expect("seed");
    let base_version = put.version_id;

    let racers: Vec<_> = (1..=8)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .put_audited(&patient("lock", n), Some(base_version), &Audit::cli())
                    .await
            })
        })
        .collect();

    let (mut won, mut lost) = (0, 0);
    for r in racers {
        match r.await.expect("join") {
            Ok(_) => won += 1,
            Err(_) => lost += 1,
        }
    }
    assert_eq!(
        won, 1,
        "exactly one writer may win a version-guarded update"
    );
    assert_eq!(lost, 7, "the losers must be refused, not silently applied");

    let got = store
        .get("Patient", "lock")
        .await
        .expect("read")
        .expect("present");
    assert_coherent(&got);
}

/// H5.4 — racing unguarded writers produce distinct consecutive versions, and
/// the chain still verifies.
///
/// The chain digest of version *n* commits to the digest of version *n−1*, so a
/// race that interleaved two appends would leave two rows claiming the same
/// predecessor and a chain that verifies for neither. Asserting the versions
/// alone would miss that; asserting the chain alone would not localise it.
#[tokio::test]
async fn racing_writers_get_distinct_versions_and_a_verifiable_chain() {
    let Some((store, _db)) = fresh("versions").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    store
        .put(&patient("ver", 0), &Audit::cli())
        .await
        .expect("seed");

    const WRITERS: usize = 12;
    let racers: Vec<_> = (1..=WRITERS)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move { store.put(&patient("ver", n), &Audit::cli()).await })
        })
        .collect();

    let mut versions = Vec::new();
    for r in racers {
        versions.push(r.await.expect("join").expect("write").version_id);
    }
    versions.sort_unstable();

    let distinct: std::collections::HashSet<_> = versions.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        WRITERS,
        "two writers were handed the same version_id: {versions:?}"
    );
    assert_eq!(
        versions,
        (2..=(WRITERS as i64 + 1)).collect::<Vec<_>>(),
        "versions must be consecutive from the seed, with no gaps: {versions:?}"
    );

    let history = store.history("Patient", "ver").await.expect("history");
    assert_eq!(history.len(), WRITERS + 1, "one history row per write");

    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "the chain does not verify after concurrent appends: {breaks:?}"
    );
}

// Audit F-121: everything above shares one handle, so its connection mutex (and,
// until F-121, an in-process write gate) did the serialising. The tests below
// give every racer its own handle on one file, as separate processes would
// have, so only the database transaction stands between them.

const HANDLES: usize = 6;
const ROUNDS: usize = 5;

async fn handles(db: &std::path::Path) -> Vec<Arc<SqliteStore>> {
    let mut out = Vec::with_capacity(HANDLES);
    for _ in 0..HANDLES {
        let store = second_handle(db).await;
        // Attach before the race, so the racers start level.
        store.installed_checksum().await.expect("attach");
        out.push(store);
    }
    out
}

/// Exactly one `Ok`, and every loser an explicit version conflict — not a
/// driver error such as `SQLITE_BUSY`.
async fn race_puts(stores: &[Arc<SqliteStore>], id: &str, expected: i64) {
    let racers: Vec<_> = stores
        .iter()
        .enumerate()
        .map(|(n, store)| {
            let store = store.clone();
            let body = patient(id, n + 1);
            tokio::spawn(async move {
                store
                    .put_audited(&body, Some(expected), &Audit::cli())
                    .await
            })
        })
        .collect();
    let mut won = 0;
    let mut other = Vec::new();
    for r in racers {
        match r.await.expect("join") {
            Ok(_) => won += 1,
            Err(StoreError::Conflict { expected: e, .. }) => assert_eq!(e, expected),
            Err(e) => other.push(e.to_string()),
        }
    }
    assert!(other.is_empty(), "losers must see Conflict: {other:?}");
    assert_eq!(won, 1, "exactly one writer may win {id} at {expected}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_handles_guarded_updates_have_one_winner() {
    let Some((store, db)) = fresh("handles-ifmatch").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let mut version = store
        .put(&patient("multi", 0), &Audit::cli())
        .await
        .expect("seed")
        .version_id;
    let stores = handles(&db).await;
    for _ in 0..ROUNDS {
        race_puts(&stores, "multi", version).await;
        version += 1;
    }
    let history = store.history("Patient", "multi").await.expect("history");
    assert_eq!(history.len(), ROUNDS + 1);
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_handles_create_expected_zero_has_one_winner() {
    let Some((store, db)) = fresh("handles-create0").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let stores = handles(&db).await;
    for round in 0..ROUNDS {
        let id = format!("new-{round}");
        race_puts(&stores, &id, 0).await;
        let history = store.history("Patient", &id).await.expect("history");
        assert_eq!(history.len(), 1, "{id}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_handles_conditional_create_makes_one_resource() {
    let Some((store, db)) = fresh("handles-condcreate").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let stores = handles(&db).await;
    for round in 0..ROUNDS {
        let mrn = format!("{round:05}");
        let criteria = vec![("identifier".to_string(), format!("urn:mrn|{mrn}"))];
        let racers: Vec<_> = stores
            .iter()
            .enumerate()
            .map(|(n, handle)| {
                let handle = handle.clone();
                let criteria = criteria.clone();
                let body = json!({
                    "resourceType": "Patient",
                    "id": format!("cc-{round}-{n}"),
                    "identifier": [{"system": "urn:mrn", "value": mrn}]
                });
                tokio::spawn(async move {
                    handle
                        .conditional_create_audited("Patient", &criteria, &body, &Audit::cli())
                        .await
                })
            })
            .collect();
        let (mut created, mut existing) = (0, 0);
        for r in racers {
            match r.await.expect("join").expect("conditional create") {
                CondCreate::Created(_) => created += 1,
                CondCreate::Existing(_) => existing += 1,
                CondCreate::Multiple => panic!("criteria matched several resources"),
            }
        }
        assert_eq!((created, existing), (1, HANDLES - 1), "round {round}");
        let all = store
            .search("Patient", &criteria, 100, 0)
            .await
            .expect("search");
        assert_eq!(all.len(), 1, "round {round}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_handles_conditional_delete_reports_one_deletion() {
    let Some((store, db)) = fresh("handles-conddelete").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let stores = handles(&db).await;
    for round in 0..ROUNDS {
        let id = format!("cd-{round}");
        let mrn = format!("{round:05}");
        store
            .put(
                &json!({
                    "resourceType": "Patient",
                    "id": id,
                    "identifier": [{"system": "urn:mrn", "value": mrn}]
                }),
                &Audit::cli(),
            )
            .await
            .expect("seed");
        let criteria = vec![("identifier".to_string(), format!("urn:mrn|{mrn}"))];
        let racers: Vec<_> = stores
            .iter()
            .map(|handle| {
                let handle = handle.clone();
                let criteria = criteria.clone();
                tokio::spawn(async move {
                    handle
                        .conditional_delete_audited("Patient", &criteria, &Audit::cli())
                        .await
                })
            })
            .collect();
        let (mut deleted, mut nothing) = (0, 0);
        for r in racers {
            match r.await.expect("join").expect("conditional delete") {
                CondDelete::Deleted => deleted += 1,
                CondDelete::NoMatch => nothing += 1,
                CondDelete::Multiple => panic!("criteria matched several resources"),
            }
        }
        assert_eq!((deleted, nothing), (1, HANDLES - 1), "round {round}");
        let history = store.history("Patient", &id).await.expect("history");
        assert_eq!(history.len(), 2, "one create, one delete marker");
    }
}

/// H5.4c — a guarded delete removes only the version the caller read, and a
/// refused one leaves neither a change nor a history row.
#[tokio::test]
async fn guarded_delete_checks_the_version_inside_the_delete() {
    let Some((store, _db)) = fresh("guarded-delete").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let audit = Audit::cli();
    let delete = async |id: &str, expected| {
        store
            .delete_expected_audited("Patient", id, expected, &audit)
            .await
    };
    let conflict = |r: Result<bool, StoreError>| match r {
        Err(StoreError::Conflict { expected, found }) => (expected, found),
        other => panic!("expected a version conflict, got {other:?}"),
    };

    // Never existed.
    assert!(!delete("gone", None).await.expect("unguarded"));
    assert!(!delete("gone", Some(0)).await.expect("must not exist"));
    assert_eq!(conflict(delete("gone", Some(1)).await), (1, 0));

    store.put(&patient("g", 0), &audit).await.expect("v1");
    store.put(&patient("g", 1), &audit).await.expect("v2");
    assert_eq!(conflict(delete("g", Some(1)).await), (1, 2));
    assert_eq!(conflict(delete("g", Some(0)).await), (0, 2));
    assert!(store.get("Patient", "g").await.expect("get").is_some());
    assert_eq!(store.history("Patient", "g").await.expect("h").len(), 2);

    assert!(delete("g", Some(2)).await.expect("current version"));
    assert!(store.get("Patient", "g").await.expect("get").is_none());
    // Already deleted: the delete marker is version 3; non-zero expectations
    // conflict against version 3, while `Some(0)` ("no active row", H5.4e/H5.4c)
    // is a no-op returning false.
    assert_eq!(conflict(delete("g", Some(2)).await), (2, 3));
    assert_eq!(conflict(delete("g", Some(3)).await), (3, 3));
    assert!(
        !delete("g", Some(0))
            .await
            .expect("deleted matches expected=0")
    );
    assert!(!delete("g", None).await.expect("unguarded"));
    assert_eq!(store.history("Patient", "g").await.expect("h").len(), 3);
    assert!(store.verify_audit().await.expect("verify").is_empty());
}

/// A guarded delete racing a guarded update on another handle: one of the two
/// wins, never both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_handles_guarded_delete_and_update_have_one_winner() {
    let Some((store, db)) = fresh("handles-delete-update").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    let stores = handles(&db).await;
    for round in 0..ROUNDS {
        let id = format!("du-{round}");
        store
            .put(&patient(&id, 0), &Audit::cli())
            .await
            .expect("seed");
        let racers: Vec<_> = stores
            .iter()
            .enumerate()
            .map(|(n, handle)| {
                let handle = handle.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    if n % 2 == 0 {
                        handle
                            .delete_expected_audited("Patient", &id, Some(1), &Audit::cli())
                            .await
                            .map(|deleted| assert!(deleted))
                    } else {
                        handle
                            .put_audited(&patient(&id, n), Some(1), &Audit::cli())
                            .await
                            .map(drop)
                    }
                })
            })
            .collect();
        let mut won = 0;
        for r in racers {
            match r.await.expect("join") {
                Ok(()) => won += 1,
                Err(StoreError::Conflict { .. }) => {}
                Err(e) => panic!("losers must see Conflict: {e}"),
            }
        }
        assert_eq!(won, 1, "round {round}");
        let history = store.history("Patient", &id).await.expect("history");
        assert_eq!(history.len(), 2, "round {round}");
    }
}

/// R4.5a: `_total` and the page it describes come from one snapshot, whatever is
/// being written meanwhile.
#[tokio::test]
async fn a_total_agrees_with_its_page_under_concurrent_writes() {
    let Some((store, db)) = fresh("total").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    for id in ["a", "b"] {
        store
            .put(&patient(id, 0), &Audit::cli())
            .await
            .expect("seed");
    }
    // A second connection, as in `reads_never_tear_under_concurrent_writes`.
    let reader = second_handle(&db).await;
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = tokio::spawn({
        let (store, done) = (store.clone(), done.clone());
        async move {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                store
                    .put(
                        &json!({"resourceType": "Patient", "id": "flicker"}),
                        &Audit::cli(),
                    )
                    .await
                    .expect("put");
                store
                    .delete("Patient", "flicker", &Audit::cli())
                    .await
                    .expect("delete");
            }
        }
    });
    let mut seen = std::collections::BTreeSet::new();
    let mut torn = Vec::new();
    // Until both sizes have been seen, so the writer is known to have overlapped.
    for i in 0..5000 {
        let page = reader
            .search_page("Patient", &[], 100, 0, &[], true, None)
            .await
            .expect("search");
        seen.insert(page.ids.len());
        if page.total != i64::try_from(page.ids.len()).ok() {
            torn.push((page.total, page.ids.len()));
        }
        if i >= 300 && seen.len() > 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    writer.await.expect("writer");
    assert!(seen.len() > 1, "the writer never overlapped: {seen:?}");
    assert!(
        torn.is_empty(),
        "(_total, page length) disagreed {} times: {:?}",
        torn.len(),
        torn.first()
    );
}

fn observation_for(id: &str, patient_id: &str, n: usize) -> Value {
    json!({
        "resourceType": "Observation",
        "id": id,
        "status": "final",
        "code": { "coding": [{ "system": "http://loinc.org", "code": format!("gen-{n}") }] },
        "subject": { "reference": format!("Patient/{patient_id}") },
        "valueString": format!("Gen-{n}")
    })
}

fn obs_generation(o: &Value) -> Option<usize> {
    o.get("valueString")?
        .as_str()?
        .strip_prefix("Gen-")?
        .parse()
        .ok()
}

/// R4.5 + M14.19a + F-163: a multi-resource `transact_audited` batch commits in
/// one `BEGIN IMMEDIATE` transaction and `get_all` reads in one deferred WAL
/// snapshot, so a second handle racing writes never observes Patient at
/// generation `k` beside Observation at generation `k + 1`.
#[tokio::test]
async fn transact_bundles_are_atomic_across_handles_under_concurrent_get_all() {
    use fhir_sqlite_store::TxOp;

    let Some((writer, db)) = fresh("tx-iso").await else {
        eprintln!("skipping: no r5 relmap asset");
        return;
    };
    writer
        .transact(&[
            TxOp::Put {
                resource: patient("p", 0),
                expected: Some(0),
            },
            TxOp::Put {
                resource: observation_for("obs", "p", 0),
                expected: Some(0),
            },
        ])
        .await
        .expect("seed bundle");

    let reader = second_handle(&db).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let audit = Audit::cli();
    let keys = vec![
        ("Patient".to_string(), "p".to_string()),
        ("Observation".to_string(), "obs".to_string()),
    ];
    // A handle attaches its schema file on first use, and that can wait for a
    // writer. Do it before the race: otherwise the first read can land after
    // the last write, and the reader has overlapped nothing.
    // Its version is not counted as seen: only reads made during the race are.
    let warm = reader.get_all(&keys).await.expect("first get_all");
    assert!(
        warm.iter().all(Option::is_some),
        "the seed bundle is readable"
    );
    let mut seen_versions = std::collections::BTreeSet::new();

    let writer_task = tokio::spawn({
        let (writer, barrier, audit) = (writer.clone(), barrier.clone(), audit.clone());
        async move {
            barrier.wait().await;
            for k in 1..=60usize {
                writer
                    .transact_audited(
                        &[
                            TxOp::Put {
                                resource: patient("p", k),
                                expected: Some(i64::try_from(k).expect("version")),
                            },
                            TxOp::Put {
                                resource: observation_for("obs", "p", k),
                                expected: Some(i64::try_from(k).expect("version")),
                            },
                        ],
                        &audit,
                    )
                    .await
                    .expect("atomic bundle update");
            }
        }
    });

    barrier.wait().await;
    let mut skewed = Vec::new();
    // Until the writer ends, however it ends, and then once more. This loop
    // used to go on until two versions had been seen. A reader that saw one
    // then never stopped, where the assertion below was written to fail
    // (2026-12-10: the store suite hung here under CI's flags, release and
    // `--test-threads=1`, once in three local runs).
    let mut last = false;
    while !last {
        last = writer_task.is_finished();
        let pair = reader.get_all(&keys).await.expect("get_all");
        assert_eq!(pair.len(), 2);
        let pat = pair[0].as_ref().expect("Patient/p present");
        let obs = pair[1].as_ref().expect("Observation/obs present");
        assert_coherent(&pat.resource);
        let p_gen = generation(&pat.resource).expect("patient generation");
        let o_gen = obs_generation(&obs.resource).expect("obs generation");
        seen_versions.insert(pat.version_id);
        if p_gen != o_gen || pat.version_id != obs.version_id {
            skewed.push((p_gen, pat.version_id, o_gen, obs.version_id));
        }
        tokio::task::yield_now().await;
    }

    writer_task.await.expect("writer task");
    assert!(
        seen_versions.len() > 1,
        "reader and writer never overlapped: {seen_versions:?}"
    );
    assert!(
        skewed.is_empty(),
        "get_all observed torn cross-resource transaction {} times: {:?}",
        skewed.len(),
        skewed.first()
    );
    assert!(
        writer
            .verify_audit()
            .await
            .expect("verify audit")
            .is_empty()
    );
}
