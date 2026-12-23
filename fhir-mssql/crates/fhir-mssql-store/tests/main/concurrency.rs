//! Adversarial concurrency (spec T11.6), ported from the MySQL suite.
//!
//! This port had no concurrency suite at all. Writing one for `fhir-mysql`
//! found real defects, so the expectation here was not "confirm it works" but
//! "find out".
//!
//! Two properties are in scope, and two are not:
//!
//! - **Torn reads (R4.5).** A read spans a base table and many child tables.
//!   `get` wraps the read in `BEGIN TRANSACTION … ROLLBACK TRANSACTION` for
//!   exactly this reason — statements issued outside a transaction each land
//!   on whatever the table looks like at that instant, and a concurrent write
//!   between them would reconstruct a resource that never existed.
//! - **Version assignment (H5.4).** N racing writers must produce N distinct
//!   consecutive versions and a chain that still verifies. `put` takes
//!   `WITH (UPDLOCK, ROWLOCK)` on the base row before reading the chain tip,
//!   which is the serialisation this test is checking for.
//!
//! Not tested here, because this port does not implement them: conditional
//! create/delete, and version-guarded (`If-Match`) updates. There is no
//! `put_audited` and no `expected_version` anywhere in the crate. Their
//! absence belongs in the conformance matrix, not in a test asserting a
//! missing feature.
//!
//! Needs `FHIR_MSSQL_TEST_DSN`; `scripts/db.sh up` prints it. Run with
//! `--test-threads=1` alongside the rest of this port's live suite (see
//! `mssql_store.rs`) — each test here is itself internally concurrent, and
//! running several of *those* concurrently against one small container is
//! its own way to deadlock.

use std::sync::Arc;

use fhir_mssql_map::model::RelMap;
use fhir_mssql_store::mssql::MsSqlStore;
use serde_json::{Value, json};

use crate::common;

fn dsn() -> Option<String> {
    common::dsn().map(str::to_string)
}

fn relmap() -> Option<Arc<RelMap>> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    let bytes = std::fs::read(path).ok()?;
    RelMap::from_gz_bytes(&bytes).ok().map(Arc::new)
}

/// Only `Patient`: creating every table takes a long time.
fn sampled(schema: &str) -> Option<Arc<RelMap>> {
    let mut m = (*relmap()?).clone();
    m.resources.retain(|k, _| k == "Patient");
    assert!(!m.resources.is_empty(), "Patient missing from the r5 map");
    m.schema = schema.to_string();
    Some(Arc::new(m))
}

async fn fresh(schema: &str) -> Option<Arc<MsSqlStore>> {
    let store = MsSqlStore::connect(&dsn()?, sampled(schema)?)
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("concurrency-checksum").await.expect("init");
    Some(Arc::new(store))
}

/// Every field encodes the same generation, so an incoherent mix is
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
    p.pointer("/name/0/family")?
        .as_str()?
        .trim_start_matches("Family")
        .parse()
        .ok()
}

/// `family` is on a child table, `given` on a grandchild, `telecom` on
/// another child, `active` on the base table — so a torn read shows up as a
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
/// different connections even through one handle. No second handle is needed
/// to reach the race.
///
/// **Fixed, in two tries.** SQL Server's default `READ COMMITTED` isolation
/// does not give a multi-statement transaction one snapshot the way
/// PostgreSQL's/MySQL's default does. The first fix attempted —
/// `READ_COMMITTED_SNAPSHOT` alone — was tried live and **did not** stop the
/// torn read: it only gives each individual statement its own snapshot, not
/// the whole transaction one. What actually works is `get` issuing
/// `SET TRANSACTION ISOLATION LEVEL SNAPSHOT` before its `BEGIN TRANSACTION`,
/// which needs `ALLOW_SNAPSHOT_ISOLATION` at the database level
/// (`scripts/db.sh`'s `post_ready`) — and needs a database this port can run
/// `ALTER DATABASE` against at all, which is why the DSN now names one
/// (`database=fhir_mssql`) rather than landing in `master`, where the option
/// cannot be set. See the long comment on `get` in `mssql.rs` and `M14.25` in
/// `spec/14-mssql-dialect.md`.
#[tokio::test]
async fn reads_never_tear_under_concurrent_writes() {
    let Some(store) = fresh("fhir_mssql_conc_torn").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store
        .put(&patient("torn", 0), &fhir_mssql_store::Audit::default())
        .await
        .expect("seed");

    let writer = tokio::spawn({
        let store = store.clone();
        async move {
            for n in 1..=120 {
                store
                    .put(&patient("torn", n), &fhir_mssql_store::Audit::default())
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

    // Without these the test passes trivially on a reader that saw nothing,
    // or one that only ever saw the seed (T11.12).
    assert!(seen > 0, "the reader never saw the resource at all");
    assert!(
        distinct > 1,
        "the reader only ever saw one generation, so it never raced the writer \
         and this test proved nothing"
    );

    store.drop_schema().await.expect("drop");
}

/// H5.4 — racing writers produce distinct consecutive versions, and the
/// chain still verifies.
///
/// The chain digest of version *n* commits to the digest of *n−1*. Two
/// writers that read the same tip append two rows claiming the same
/// predecessor, and the chain then verifies for neither. Asserting versions
/// alone would miss that; asserting the chain alone would not localise it.
#[tokio::test]
async fn racing_writers_get_distinct_versions_and_a_verifiable_chain() {
    let Some(store) = fresh("fhir_mssql_conc_ver").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    store
        .put(&patient("ver", 0), &fhir_mssql_store::Audit::default())
        .await
        .expect("seed");

    const WRITERS: usize = 8;
    let racers: Vec<_> = (1..=WRITERS)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .put(&patient("ver", n), &fhir_mssql_store::Audit::default())
                    .await
            })
        })
        .collect();

    let mut versions = Vec::new();
    let mut refused = 0usize;
    for r in racers {
        match r.await.expect("join") {
            Ok(p) => versions.push(p.version_id),
            // A writer refused under contention is acceptable — a lost
            // update silently accepted is not. Count them so the assertion
            // below can tell the two apart.
            Err(_) => refused += 1,
        }
    }
    versions.sort_unstable();
    eprintln!(
        "{} succeeded, {refused} refused: {versions:?}",
        versions.len()
    );

    // Every one of these matters, and the first alone would pass trivially
    // if seven of eight writers had been refused — the "floor of at least 20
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

    store.drop_schema().await.expect("drop");
}

/// R4.5a: `_total` and the page it describes come from one snapshot, whatever is
/// being written meanwhile.
#[tokio::test]
async fn a_total_agrees_with_its_page_under_concurrent_writes() {
    let Some(store) = fresh("fhir_mssql_conc_total").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    for id in ["a", "b"] {
        store
            .put(&patient(id, 0), &fhir_mssql_store::Audit::default())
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
                        &fhir_mssql_store::Audit::default(),
                    )
                    .await
                    .expect("put");
                store
                    .delete("Patient", "flicker", &fhir_mssql_store::Audit::default())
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

/// M14.25a: `get` and `search_page` set `SNAPSHOT` isolation on a pooled
/// connection and reset it at the end. A future dropped part-way never reaches
/// the end, so the pool resets it before handing the connection out again.
#[tokio::test]
async fn a_pooled_connection_does_not_keep_snapshot_isolation() {
    let Some(store) = fresh("fhir_mssql_conc_isolation").await else {
        eprintln!("skipping: set FHIR_MSSQL_TEST_DSN to run");
        return;
    };
    // What an abandoned read leaves behind. One caller at a time, so the pool
    // hands the same connection out again.
    store
        .exec_raw("SET TRANSACTION ISOLATION LEVEL SNAPSHOT; BEGIN TRANSACTION")
        .await
        .expect("leave it");
    for _ in 0..10 {
        // 5 is SNAPSHOT, 2 is READ COMMITTED.
        store
            .exec_raw(
                "IF (SELECT transaction_isolation_level FROM sys.dm_exec_sessions \
                     WHERE session_id = @@SPID) <> 2 \
                 THROW 50001, 'isolation level leaked to the next borrower', 1",
            )
            .await
            .expect("the next borrower");
    }
    store.drop_schema().await.expect("drop");
}

/// H5.4b: writers of an id with no current row are serialised too, so racing
/// creates each get a version instead of colliding on one.
#[tokio::test]
async fn racing_creates_of_one_id_all_succeed() {
    let Some(store) = fresh("fhir_mssql_conc_create").await else {
        return;
    };
    let racers: Vec<_> = (1..=8)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .put(&patient("new", n), &fhir_mssql_store::Audit::default())
                    .await
            })
        })
        .collect();
    let mut outcomes = Vec::new();
    for r in racers {
        let put = r.await.expect("join").expect("every writer gets its turn");
        outcomes.push((put.version_id, put.created));
    }
    outcomes.sort_unstable();
    assert_eq!(
        outcomes,
        (1..=8).map(|v| (v, v == 1)).collect::<Vec<_>>(),
        "one create, then updates"
    );
    assert!(store.verify_audit().await.expect("verify").is_empty());
    store.drop_schema().await.expect("drop");
}

/// H5.4b, M3.18: an erasure of an id with no current row waits for a create of
/// it that is under way, and then erases that version too.
#[tokio::test]
async fn an_erasure_waits_for_a_create_of_the_same_id() {
    let schema = "fhir_mssql_conc_erase";
    let Some(store) = fresh(schema).await else {
        return;
    };
    let audit = fhir_mssql_store::Audit::default();
    store.put(&patient("p", 0), &audit).await.expect("v1");
    store.delete("Patient", "p", &audit).await.expect("v2");
    // Version 3 stays uncommitted for a while after its last row is written.
    store
        .exec_raw(&format!(
            "CREATE TRIGGER [{schema}].[slow_v3] ON [{schema}].[patient_history] AFTER INSERT AS \
             IF EXISTS (SELECT 1 FROM inserted WHERE [version_id] = 3) WAITFOR DELAY '00:00:05'"
        ))
        .await
        .expect("trigger");
    let create = tokio::spawn({
        let store = store.clone();
        async move {
            store
                .put(&patient("p", 1), &fhir_mssql_store::Audit::default())
                .await
        }
    });
    let under_way = format!(
        "IF NOT EXISTS (SELECT 1 FROM [{schema}].[patient_history] WITH (NOLOCK) \
         WHERE [version_id] = 3) THROW 50001, 'not yet', 1"
    );
    while store.exec_raw(&under_way).await.is_err() {
        assert!(!create.is_finished(), "the create ended unobserved");
    }
    let report = store.purge("Patient", "p", &audit).await.expect("purge");
    assert_eq!(create.await.expect("join").expect("create").version_id, 3);

    assert!(report.existed);
    assert_eq!(report.versions_erased, 3, "the create's version included");
    assert!(store.get("Patient", "p").await.expect("get").is_none());
    let left: Vec<char> = store
        .history("Patient", "p")
        .await
        .expect("history")
        .iter()
        .map(|h| h.op)
        .collect();
    assert_eq!(left, ['P']);
    store.drop_schema().await.expect("drop");
}
