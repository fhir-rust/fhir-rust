//! Adversarial concurrency (spec T11.6), ported from the PostgreSQL suite.
//!
//! This port had no concurrency suite at all. Writing one for `fhir-sqlite`
//! found three defects beyond F-20, so the expectation here was not "confirm it
//! works" but "find out".
//!
//! Two properties are in scope, and two are not:
//!
//! - **Torn reads (R4.5).** A read spans a base table and many child tables.
//!   Issued as separate statements outside a transaction, a concurrent write
//!   between them reconstructs a resource that never existed. MariaDB's default
//!   isolation is `REPEATABLE READ`, but that is a property of a *transaction* —
//!   statements issued outside one each get their own snapshot.
//! - **Version assignment (H5.4).** N racing writers must produce N distinct
//!   consecutive versions and a chain that still verifies. The chain digest of
//!   version *n* commits to the digest of *n−1*, so two writers reading the same
//!   tip would append two rows claiming the same predecessor.
//!
//! Version-guarded writes race in `guarded_writes.rs`. Conditional create and
//! delete are not tested, because this port does not implement them.
//!
//! Needs `FHIR_MARIADB_TEST_DSN`; `scripts/db.sh up` prints it.

use std::sync::Arc;

use fhir_mariadb_map::model::RelMap;
use fhir_mariadb_store::mariadb::MariaDbStore;
use serde_json::{Value, json};

use crate::common;

fn dsn() -> Option<String> {
    common::dsn().map(str::to_string)
}

fn relmap() -> Option<Arc<RelMap>> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mariadb-map/assets/fhir-mariadb-relmap-r5.json.gz");
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok().map(Arc::new)
}

/// Only `Patient`: creating every InnoDB table takes tens of minutes.
fn sampled(schema: &str) -> Option<Arc<RelMap>> {
    let mut m = (*relmap()?).clone();
    m.resources.retain(|k, _| k == "Patient");
    assert!(!m.resources.is_empty(), "Patient missing from the r5 map");
    m.schema = schema.to_string();
    Some(Arc::new(m))
}

async fn fresh(schema: &str) -> Option<Arc<MariaDbStore>> {
    let store = MariaDbStore::connect(&dsn()?, sampled(schema)?)
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("concurrency-checksum").await.expect("init");
    Some(Arc::new(store))
}

/// Every field encodes the same generation, so an incoherent mix is detectable
/// without knowing which generation a reader should have seen.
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
    p.pointer("/name/0/family")?
        .as_str()?
        .trim_start_matches("Family")
        .parse()
        .ok()
}

/// `family` is on a child table, `given` on a grandchild, `telecom` on another
/// child, `active` on the base table — so a torn read shows up as a
/// disagreement between them.
fn assert_coherent(p: &Value) {
    let n = generation(p).expect("family present and well-formed");
    assert_eq!(
        p.pointer("/name/0/given/0").and_then(Value::as_str),
        Some(format!("Given{n}").as_str()),
        "torn read: {p}"
    );
    assert_eq!(
        p.pointer("/name/0/given/1").and_then(Value::as_str),
        Some(format!("Middle{n}").as_str()),
        "torn read: {p}"
    );
    assert_eq!(
        p.pointer("/telecom/0/value").and_then(Value::as_str),
        Some(format!("{n:06}").as_str()),
        "torn read: {p}"
    );
    assert_eq!(
        p.get("active").and_then(Value::as_bool),
        Some(n.is_multiple_of(2)),
        "torn read: {p}"
    );
}

/// R4.5 — a reader must never observe a half-applied write.
///
/// Unlike SQLite, this store is pool-backed, so a reader and a writer land on
/// different connections even through one handle. No second handle is needed to
/// reach the race.
#[tokio::test]
async fn reads_never_tear_under_concurrent_writes() {
    let Some(store) = fresh("fhir_mariadb_conc_torn").await else {
        eprintln!("skipping: set FHIR_MARIADB_TEST_DSN to run");
        return;
    };
    store
        .put(&patient("torn", 0), &fhir_mariadb_store::Audit::default())
        .await
        .expect("seed");

    let writer = tokio::spawn({
        let store = store.clone();
        async move {
            for n in 1..=120 {
                store
                    .put(&patient("torn", n), &fhir_mariadb_store::Audit::default())
                    .await
                    .expect("write");
            }
        }
    });

    let reader = tokio::spawn({
        let store = store.clone();
        async move {
            let mut seen = 0usize;
            let mut generations = std::collections::HashSet::new();
            for _ in 0..400 {
                if let Some(got) = store.get("Patient", "torn").await.expect("read") {
                    assert_coherent(&got);
                    generations.insert(generation(&got).expect("generation"));
                    seen += 1;
                }
                tokio::task::yield_now().await;
            }
            (seen, generations.len())
        }
    });

    writer.await.expect("writer");
    let (seen, distinct) = reader.await.expect("reader");

    // Without these the test passes trivially on a reader that saw nothing, or
    // one that only ever saw the seed (T11.12).
    assert!(seen > 0, "the reader never saw the resource at all");
    assert!(
        distinct > 1,
        "the reader only ever saw one generation, so it never raced the writer \
         and this test proved nothing"
    );
}

/// H5.4 — racing writers produce distinct consecutive versions, and the chain
/// still verifies.
///
/// The chain digest of version *n* commits to the digest of *n−1*. Two writers
/// that read the same tip append two rows claiming the same predecessor, and the
/// chain then verifies for neither. Asserting versions alone would miss that;
/// asserting the chain alone would not localise it.
#[tokio::test]
async fn racing_writers_get_distinct_versions_and_a_verifiable_chain() {
    let Some(store) = fresh("fhir_mariadb_conc_ver").await else {
        eprintln!("skipping: set FHIR_MARIADB_TEST_DSN to run");
        return;
    };
    store
        .put(&patient("ver", 0), &fhir_mariadb_store::Audit::default())
        .await
        .expect("seed");

    const WRITERS: usize = 8;
    let racers: Vec<_> = (1..=WRITERS)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .put(&patient("ver", n), &fhir_mariadb_store::Audit::default())
                    .await
            })
        })
        .collect();

    let mut versions = Vec::new();
    let mut refused = 0usize;
    for r in racers {
        match r.await.expect("join") {
            Ok(p) => versions.push(p.version_id),
            // A writer refused under contention is acceptable — a lost update
            // silently accepted is not. Count them so the assertion below can
            // tell the two apart.
            Err(_) => refused += 1,
        }
    }
    versions.sort_unstable();
    eprintln!(
        "{} succeeded, {refused} refused: {versions:?}",
        versions.len()
    );

    // Every one of these matters, and the first alone would pass trivially if
    // seven of eight writers had been refused — the "floor of at least 20
    // tolerates losing four of twenty-four" failure T11.11 warns about.
    let distinct: std::collections::HashSet<_> = versions.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        versions.len(),
        "two writers were handed the same version_id: {versions:?}"
    );
    assert_eq!(
        versions.len() + refused,
        WRITERS,
        "a write neither succeeded nor was refused, so one vanished"
    );
    assert!(
        versions.len() > WRITERS / 2,
        "only {} of {WRITERS} writers made progress ({refused} refused); this \
         port serialises so hard the test above proves little",
        versions.len()
    );
    assert_eq!(
        versions,
        (2..=(versions.len() as i64 + 1)).collect::<Vec<_>>(),
        "successful versions must be consecutive from the seed: {versions:?}"
    );

    let history = store.history("Patient", "ver").await.expect("history");
    assert_eq!(
        history.len(),
        versions.len() + 1,
        "history rows must match the writes that succeeded"
    );

    let breaks = store.verify_audit().await.expect("verify");
    assert!(
        breaks.is_empty(),
        "the chain does not verify after concurrent appends: {breaks:?}"
    );
}

/// R4.5a: `_total` and the page it describes come from one snapshot, whatever is
/// being written meanwhile.
#[tokio::test]
async fn a_total_agrees_with_its_page_under_concurrent_writes() {
    let Some(store) = fresh("fhir_mariadb_conc_total").await else {
        eprintln!("skipping: set FHIR_MARIADB_TEST_DSN to run");
        return;
    };
    for id in ["a", "b"] {
        store
            .put(&patient(id, 0), &fhir_mariadb_store::Audit::default())
            .await
            .expect("seed");
    }
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = tokio::spawn({
        let (store, done) = (store.clone(), done.clone());
        async move {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                store
                    .put(
                        &json!({"resourceType": "Patient", "id": "flicker"}),
                        &fhir_mariadb_store::Audit::default(),
                    )
                    .await
                    .expect("put");
                store
                    .delete("Patient", "flicker", &fhir_mariadb_store::Audit::default())
                    .await
                    .expect("delete");
            }
        }
    });
    let mut seen = std::collections::BTreeSet::new();
    let mut torn = Vec::new();
    // Until both sizes have been seen, so the writer is known to have overlapped.
    for i in 0..5000 {
        let page = store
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

/// A write waits only so long for another one of the same resource, and then says
/// so. An upgrade does the same when another is under way.
#[tokio::test]
async fn a_writer_that_waits_too_long_says_what_it_waited_for() {
    use mysql_async::prelude::Queryable;
    let Some(store) = fresh("fhir_mariadb_conc_busy").await else {
        return;
    };
    let audit = fhir_mariadb_store::Audit::default();
    store.put(&patient("p", 0), &audit).await.expect("seed");
    let opts = mysql_async::Opts::from_url(&dsn().expect("dsn")).expect("opts");
    let mut other = mysql_async::Conn::new(opts).await.expect("raw");
    other.query_drop("BEGIN").await.expect("begin");
    other
        .query_drop("SELECT 1 FROM `fhir_mariadb_conc_busy`.`patient` WHERE `id` = 'p' FOR UPDATE")
        .await
        .expect("lock the row");

    // The first writer holds the resource's named lock and waits for the row.
    let first = store.clone();
    let first = tokio::spawn(async move {
        first
            .put(&patient("p", 1), &fhir_mariadb_store::Audit::default())
            .await
    });
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let late = store.put(&patient("p", 2), &audit).await;
    let late = late.expect_err("the lock is taken").to_string();
    assert!(
        late.contains("timed out waiting for another write of the same resource"),
        "{late}"
    );
    other.query_drop("ROLLBACK").await.expect("rollback");
    let first = first.await.expect("join").expect("the first write");
    assert_eq!(first.version_id, 2);
    let kept = store.get("Patient", "p").await.expect("get").expect("kept");
    assert_eq!(kept, patient("p", 1));
    store.drop_schema().await.expect("drop");
}
