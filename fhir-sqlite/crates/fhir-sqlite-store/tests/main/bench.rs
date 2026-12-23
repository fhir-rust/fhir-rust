//! Index-plan gate (`M14.21`) and optional release benchmark (`T11.5`, `T28`,
//! `PM-72`).
//!
//! `explain_query_plan_uses_search_indexes_without_table_scans` runs
//! unconditionally in every `cargo test` run and fails if any canonical
//! search query falls back to a SQLite table scan (`SCAN`).
//!
//! `bench_full_r5_install_load_reads_and_jsonb_comparison` is gated on
//! `FHIR_SQLITE_BENCH=<n>` (with `n >= 200`, e.g. `10000`) and prints full R5
//! install/drop cost, write/read/audit throughput, and a same-engine
//! normalized relational vs SQLite `jsonb()` query comparison:
//!
//! ```sh
//! FHIR_SQLITE_BENCH=10000 cargo test --manifest-path fhir-sqlite/Cargo.toml \
//!   --release --locked -p fhir-sqlite-store --test main bench:: -- --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use fhir_sqlite_store::sqlite_search::build_search_sql;
use fhir_sqlite_store::{Audit, TxOp};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::{Value, json};

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch")
            .join(format!("bench-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir scratch");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn explain_details(conn: &Connection, sql: &str, binds: &[String]) -> Vec<String> {
    let eqp = format!("EXPLAIN QUERY PLAN {sql}");
    let mut stmt = conn.prepare(&eqp).expect("prepare EXPLAIN QUERY PLAN");
    let rows = stmt
        .query_map(params_from_iter(binds.iter()), |row| {
            row.get::<_, String>(3)
        })
        .expect("run EXPLAIN QUERY PLAN");
    rows.map(|r| r.expect("detail row")).collect()
}

fn assert_indexed_no_scan(conn: &Connection, label: &str, sql: &str, binds: &[String]) {
    let details = explain_details(conn, sql, binds);
    let uses_index = details
        .iter()
        .any(|d| d.contains("USING INDEX") || d.contains("USING COVERING INDEX"));
    let has_scan = details.iter().any(|d| d.trim_start().starts_with("SCAN "));
    assert!(
        uses_index && !has_scan,
        "{label} expected index lookup without SCAN; SQL:\n{sql}\nEXPLAIN QUERY PLAN:\n{}",
        details.join("\n")
    );
}

#[tokio::test]
async fn explain_query_plan_uses_search_indexes_without_table_scans() {
    let mut map = RelMap::bundled("r5").expect("bundled r5");
    map.resources.retain(|k, _| {
        matches!(
            k.as_str(),
            "Patient" | "Practitioner" | "Observation" | "DiagnosticReport"
        )
    });
    let map = Arc::new(map);
    let scratch = ScratchDir::new("eqp");
    let db = scratch.path().join("fhir.sqlite");

    let store = SqliteStore::open(&db, Arc::clone(&map))
        .await
        .expect("open store");
    store.init("eqp").await.expect("init");

    let audit = Audit::cli();
    store
        .put(
            &json!({
                "resourceType": "Practitioner",
                "id": "pract-1",
                "name": [{"family": "Smith"}]
            }),
            &audit,
        )
        .await
        .expect("put practitioner");
    store
        .put(
            &json!({
                "resourceType": "Patient",
                "id": "bench-p42",
                "identifier": [{"system": "http://bench.example/mrn", "value": "MRN77"}],
                "name": [{"family": "Family42", "given": ["Given42"]}],
                "birthDate": "1980-06-15",
                "generalPractitioner": [{"reference": "Practitioner/pract-1"}]
            }),
            &audit,
        )
        .await
        .expect("put patient");
    store
        .put(
            &json!({
                "resourceType": "Observation",
                "id": "bench-o42",
                "status": "final",
                "code": {"coding": [{"system": "http://loinc.org", "code": "1042-2"}]},
                "subject": {"reference": "Patient/bench-p42"}
            }),
            &audit,
        )
        .await
        .expect("put observation");

    let schema_db = scratch.path().join("fhir-r5.sqlite");
    let conn = Connection::open_with_flags(
        &db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open raw conn");
    conn.execute(
        "ATTACH DATABASE ?1 AS \"r5\"",
        [schema_db.to_string_lossy().as_ref()],
    )
    .expect("attach r5");

    let patient_rm = map.resources.get("Patient").expect("Patient");
    let obs_rm = map.resources.get("Observation").expect("Observation");

    let cases = [
        (
            "child token (identifier)",
            patient_rm,
            vec![(
                "identifier".to_string(),
                "http://bench.example/mrn|MRN77".to_string(),
            )],
        ),
        (
            "child bare code (identifier)",
            patient_rm,
            vec![("identifier".to_string(), "MRN77".to_string())],
        ),
        (
            "child code without a system (identifier)",
            patient_rm,
            vec![("identifier".to_string(), "|MRN77".to_string())],
        ),
        (
            "child bare code (code)",
            obs_rm,
            vec![("code".to_string(), "1042-2".to_string())],
        ),
        (
            "base _lastUpdated from an instant",
            patient_rm,
            vec![(
                "_lastUpdated".to_string(),
                "ge2026-01-01T00:00:00Z".to_string(),
            )],
        ),
        (
            "base _lastUpdated day",
            patient_rm,
            vec![("_lastUpdated".to_string(), "2026-01-01".to_string())],
        ),
        (
            "single child _norm prefix (family)",
            patient_rm,
            vec![("family".to_string(), "Family42".to_string())],
        ),
        (
            "multi-target child _norm OR (name)",
            patient_rm,
            vec![("name".to_string(), "Family42".to_string())],
        ),
        (
            "base typed reference (subject)",
            obs_rm,
            vec![("subject".to_string(), "Patient/bench-p42".to_string())],
        ),
        (
            "base target-restricted bare-id reference (patient)",
            obs_rm,
            vec![("patient".to_string(), "bench-p42".to_string())],
        ),
        (
            "base date range (birthdate)",
            patient_rm,
            vec![
                ("birthdate".to_string(), "ge1980-01-01".to_string()),
                ("birthdate".to_string(), "lt1981-01-01".to_string()),
            ],
        ),
        (
            "base date equality (birthdate)",
            patient_rm,
            vec![("birthdate".to_string(), "1980-06-15".to_string())],
        ),
        (
            "base primary key (_id)",
            patient_rm,
            vec![("_id".to_string(), "bench-p42".to_string())],
        ),
        (
            "base->child chained reference (subject:Patient.identifier)",
            obs_rm,
            vec![(
                "subject:Patient.identifier".to_string(),
                "http://bench.example/mrn|MRN77".to_string(),
            )],
        ),
        (
            "child->multi-target chained reference (general-practitioner:Practitioner.name)",
            patient_rm,
            vec![(
                "general-practitioner:Practitioner.name".to_string(),
                "Smith".to_string(),
            )],
        ),
    ];

    for (label, rm, params) in &cases {
        let compiled = build_search_sql(&map, rm, params, 20, 0, &[], None).expect(label);
        assert_indexed_no_scan(&conn, label, &compiled.sql, &compiled.binds);
    }

    // Prove this gate catches a missing index (`T11.10`, `T11.12`).
    conn.execute_batch("DROP INDEX \"r5\".\"patient_identifier_value_system_ix\";")
        .expect("drop index");
    let token = build_search_sql(
        &map,
        patient_rm,
        &[(
            "identifier".to_string(),
            "http://bench.example/mrn|MRN77".to_string(),
        )],
        20,
        0,
        &[],
        None,
    )
    .expect("token search");
    let after_drop = explain_details(&conn, &token.sql, &token.binds);
    assert!(
        after_drop
            .iter()
            .any(|d| d.trim_start().starts_with("SCAN ")),
        "expected SCAN after dropping search index, got:\n{}",
        after_drop.join("\n")
    );
}

#[derive(Debug, Clone, Copy)]
struct StatsUs {
    min: f64,
    median: f64,
    p95: f64,
    mean: f64,
}

fn summarize_us(samples: &[Duration]) -> StatsUs {
    let mut us: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1e6).collect();
    us.sort_by(f64::total_cmp);
    let len = us.len();
    let median = if len.is_multiple_of(2) {
        (us[len / 2 - 1] + us[len / 2]) / 2.0
    } else {
        us[len / 2]
    };
    let p95_idx = ((len * 95).div_ceil(100)).saturating_sub(1).min(len - 1);
    let total_us = us.iter().fold(0.0_f64, |acc, &x| acc + x);
    let mean = total_us / len as f64;
    StatsUs {
        min: us[0],
        median,
        p95: us[p95_idx],
        mean,
    }
}

fn patient_doc(k: usize) -> Value {
    json!({
        "resourceType": "Patient",
        "id": format!("bench-p{k}"),
        "active": k.is_multiple_of(2),
        "gender": (["male", "female", "other", "unknown"][k % 4]),
        "birthDate": format!("{}-{:02}-{:02}", 1930 + (k % 90), 1 + (k % 12), 1 + (k % 28)),
        "identifier": [
            {"system": "http://bench.example/mrn", "value": format!("MRN{k}")},
            {"system": "http://bench.example/alt", "value": format!("ALT{}", k % 500)}
        ],
        "name": [{"family": format!("Müller{k}"), "given": [format!("Given{}", k % 977)]}]
    })
}

fn observation_doc(k: usize, n_patients: usize) -> Value {
    json!({
        "resourceType": "Observation",
        "id": format!("bench-o{k}"),
        "status": "final",
        "code": {
            "coding": [
                {"system": "http://loinc.org", "code": format!("{}-{}", 1000 + (k % 300), k % 10)},
                {"system": "http://snomed.info/sct", "code": format!("40468400{}", k % 9)}
            ]
        },
        "subject": {"reference": format!("Patient/bench-p{}", k % n_patients)},
        "effectiveDateTime": format!(
            "20{:02}-{:02}-{:02}T10:00:00Z",
            10 + (k % 16),
            1 + (k % 12),
            1 + (k % 28)
        ),
        "valueQuantity": {
            "value": (k % 500) as f64 / 3.0,
            "system": "http://unitsofmeasure.org",
            "code": "mg/dL"
        }
    })
}

fn query_jsonb_ids(conn: &Connection, sql: &str, binds: &[&str]) -> Vec<String> {
    let mut stmt = conn.prepare_cached(sql).expect("prepare jsonb");
    let rows = stmt
        .query_map(params_from_iter(binds.iter()), |row| {
            row.get::<_, String>(0)
        })
        .expect("query jsonb");
    rows.map(|r| r.expect("id")).collect()
}

fn time_jsonb_query(
    conn: &Connection,
    sql: &str,
    binds: &[&str],
    expected_ids: &[String],
) -> StatsUs {
    let actual = query_jsonb_ids(conn, sql, binds);
    assert_eq!(actual, expected_ids, "jsonb query result mismatch");
    for _ in 0..10 {
        std::hint::black_box(query_jsonb_ids(conn, sql, binds));
    }
    let mut samples = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let ids = query_jsonb_ids(conn, sql, binds);
        samples.push(t0.elapsed());
        std::hint::black_box(ids);
    }
    summarize_us(&samples)
}

#[tokio::test]
async fn bench_full_r5_install_load_reads_and_jsonb_comparison() {
    let Ok(raw_n) = std::env::var("FHIR_SQLITE_BENCH") else {
        eprintln!("skipping: set FHIR_SQLITE_BENCH=<n> (e.g. 10000)");
        return;
    };
    let n: usize = raw_n
        .parse()
        .expect("FHIR_SQLITE_BENCH must be a positive integer");
    assert!(n >= 200, "FHIR_SQLITE_BENCH must be at least 200, got {n}");

    let map = Arc::new(RelMap::bundled("r5").expect("bundled R5 map"));
    let table_count = map
        .resources
        .values()
        .fold(0usize, |acc, r| acc + r.tables.len());
    let resource_count = map.resources.len();

    let scratch = ScratchDir::new("full-r5");
    let db = scratch.path().join("fhir.sqlite");
    let store = SqliteStore::open(&db, Arc::clone(&map))
        .await
        .expect("open store");

    let t_init = Instant::now();
    store.init("bench-r5").await.expect("full R5 init");
    let init_secs = t_init.elapsed().as_secs_f64();
    println!("BENCH install: {resource_count} resources ({table_count} tables) in {init_secs:.3}s");

    let n_patients = n / 2;
    let n_observations = n - n_patients;
    let mut resources = Vec::with_capacity(n);
    for k in 0..n_patients {
        resources.push(patient_doc(k));
    }
    for k in 0..n_observations {
        resources.push(observation_doc(k, n_patients));
    }

    let audit = Audit::cli();
    let single_count = n.min(1_000);
    let mut single_lat = Vec::with_capacity(single_count);
    let t_single = Instant::now();
    for doc in &resources[..single_count] {
        let t0 = Instant::now();
        store.put(doc, &audit).await.expect("single put");
        single_lat.push(t0.elapsed());
    }
    let single_secs = t_single.elapsed().as_secs_f64();
    let single_stats = summarize_us(&single_lat);
    println!(
        "BENCH single_put: {single_count}/{single_count} in {single_secs:.3}s ({:.1} res/s, median={:.2}ms, p95={:.2}ms)",
        single_count as f64 / single_secs,
        single_stats.median / 1e3,
        single_stats.p95 / 1e3,
    );

    let rem_count = n - single_count;
    let t_batch = Instant::now();
    for chunk in resources[single_count..].chunks(100) {
        let ops: Vec<TxOp> = chunk
            .iter()
            .cloned()
            .map(|resource| TxOp::Put {
                resource,
                expected: None,
            })
            .collect();
        store.transact(&ops).await.expect("batch transact");
    }
    let batch_secs = t_batch.elapsed().as_secs_f64();
    if rem_count > 0 {
        println!(
            "BENCH batch_transact(100): {rem_count}/{rem_count} in {batch_secs:.3}s ({:.0} res/s)",
            rem_count as f64 / batch_secs,
        );
    }

    // 500 multi-table reconstructions (250 Patient + 250 Observation).
    let read_pairs = 250usize;
    let mut read_samples = Vec::with_capacity(read_pairs * 2);
    for i in 0..read_pairs {
        let pid = format!("bench-p{}", (i * 19) % n_patients);
        let t0 = Instant::now();
        let p = store.get("Patient", &pid).await.expect("get patient");
        read_samples.push(t0.elapsed());
        assert!(p.is_some());

        let oid = format!("bench-o{}", (i * 19) % n_observations);
        let t1 = Instant::now();
        let o = store
            .get("Observation", &oid)
            .await
            .expect("get observation");
        read_samples.push(t1.elapsed());
        assert!(o.is_some());
    }
    let read_stats = summarize_us(&read_samples);
    println!(
        "BENCH get(500 multi-table): min={:.1}us median={:.1}us p95={:.1}us mean={:.1}us",
        read_stats.min, read_stats.median, read_stats.p95, read_stats.mean,
    );

    let t_audit = Instant::now();
    let breaks = store.verify_audit().await.expect("verify audit");
    let audit_secs = t_audit.elapsed().as_secs_f64();
    assert!(breaks.is_empty(), "audit chain breaks: {breaks:?}");
    println!(
        "BENCH verify_audit: {n} rows clean in {:.1}ms ({:.0} rows/s)",
        audit_secs * 1e3,
        n as f64 / audit_secs,
    );

    // Same-engine normalized relational vs SQLite binary jsonb() comparison (PM-72).
    let jsonb_db = scratch.path().join("raw-jsonb.sqlite");
    let jconn = Connection::open(&jsonb_db).expect("open jsonb db");
    jconn
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             CREATE TABLE raw_jsonb (
                 rtype TEXT NOT NULL,
                 id TEXT NOT NULL,
                 body BLOB NOT NULL,
                 PRIMARY KEY (rtype, id)
             );",
        )
        .expect("init raw_jsonb");

    let t_jsonb_load = Instant::now();
    for chunk in resources.chunks(100) {
        jconn.execute_batch("BEGIN IMMEDIATE;").expect("begin");
        {
            let mut stmt = jconn
                .prepare_cached(
                    "INSERT INTO raw_jsonb (rtype, id, body) VALUES (?1, ?2, jsonb(?3))",
                )
                .expect("prepare insert");
            for doc in chunk {
                let rtype = doc["resourceType"].as_str().expect("rtype");
                let id = doc["id"].as_str().expect("id");
                let raw = serde_json::to_string(doc).expect("serialize");
                stmt.execute([rtype, id, &raw]).expect("insert jsonb");
            }
        }
        jconn.execute_batch("COMMIT;").expect("commit");
    }
    let jsonb_load_secs = t_jsonb_load.elapsed().as_secs_f64();
    println!(
        "BENCH jsonb_ingest(100/tx): {n}/{n} in {jsonb_load_secs:.3}s ({:.0} res/s)",
        n as f64 / jsonb_load_secs,
    );

    // (label, resource type, search params, native jsonb SQL, expected ids)
    type Query<'a> = (
        &'a str,
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a str,
        Vec<&'a str>,
    );
    let queries: [Query; 4] = [
        (
            "repeating identifier token",
            "Patient",
            &[("identifier", "http://bench.example/mrn|MRN424")],
            "SELECT id FROM raw_jsonb \
             WHERE rtype = 'Patient' AND EXISTS (\
               SELECT 1 FROM json_each(body, '$.identifier') j \
               WHERE json_extract(j.value, '$.system') = ?1 \
                 AND json_extract(j.value, '$.value') = ?2\
             ) ORDER BY id ASC LIMIT 50",
            vec!["http://bench.example/mrn", "MRN424"],
        ),
        (
            "repeating LOINC coding token",
            "Observation",
            &[("code", "http://loinc.org|1042-2")],
            "SELECT id FROM raw_jsonb \
             WHERE rtype = 'Observation' AND EXISTS (\
               SELECT 1 FROM json_each(body, '$.code.coding') j \
               WHERE json_extract(j.value, '$.system') = ?1 \
                 AND json_extract(j.value, '$.code') = ?2\
             ) ORDER BY id ASC LIMIT 50",
            vec!["http://loinc.org", "1042-2"],
        ),
        (
            "scalar subject reference (unindexed jsonb)",
            "Observation",
            &[("subject", "Patient/bench-p42")],
            "SELECT id FROM raw_jsonb \
             WHERE rtype = 'Observation' \
               AND json_extract(body, '$.subject.reference') = ?1 \
             ORDER BY id ASC LIMIT 50",
            vec!["Patient/bench-p42"],
        ),
        (
            "Unicode folded family prefix (Muller42 -> Müller42*)",
            "Patient",
            &[("family", "Muller42")],
            "SELECT id FROM raw_jsonb \
             WHERE rtype = 'Patient' AND EXISTS (\
               SELECT 1 FROM json_each(body, '$.name') j \
               WHERE replace(lower(json_extract(j.value, '$.family')), 'ü', 'u') LIKE 'muller42%' \
             ) ORDER BY id ASC LIMIT 50",
            vec![],
        ),
    ];

    for (label, rtype, rel_params_slice, jsql, jbinds) in queries {
        let rel_params: Vec<(String, String)> = rel_params_slice
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();

        let expected = store
            .search(rtype, &rel_params, 50, 0)
            .await
            .expect("relational search");
        assert!(!expected.is_empty(), "{label} matched 0 rows");
        for _ in 0..10 {
            let r = store
                .search(rtype, &rel_params, 50, 0)
                .await
                .expect("warmup");
            std::hint::black_box(r);
        }
        let mut rel_samples = Vec::with_capacity(50);
        for _ in 0..50 {
            let t0 = Instant::now();
            let r = store
                .search(rtype, &rel_params, 50, 0)
                .await
                .expect("search");
            rel_samples.push(t0.elapsed());
            std::hint::black_box(r);
        }
        let rel_stats = summarize_us(&rel_samples);
        let jsonb_stats = time_jsonb_query(&jconn, jsql, &jbinds, &expected);
        println!(
            "BENCH compare [{label}] ({} hits): rel median={:.1}us (p95={:.1}us) | jsonb median={:.1}us (p95={:.1}us) | speedup={:.1}x",
            expected.len(),
            rel_stats.median,
            rel_stats.p95,
            jsonb_stats.median,
            jsonb_stats.p95,
            jsonb_stats.median / rel_stats.median,
        );
    }

    // Also measure scalar expression-index parity on jsonb for single-valued `subject.reference`.
    let t_ix = Instant::now();
    jconn
        .execute_batch(
            "CREATE INDEX raw_jsonb_subject_ix ON raw_jsonb (rtype, json_extract(body, '$.subject.reference'));",
        )
        .expect("create expr index");
    let ix_ms = t_ix.elapsed().as_secs_f64() * 1e3;
    let subj_params = vec![("subject".to_string(), "Patient/bench-p42".to_string())];
    let subj_expected = store
        .search("Observation", &subj_params, 50, 0)
        .await
        .expect("subj expected");
    let subj_jsonb_indexed = time_jsonb_query(
        &jconn,
        "SELECT id FROM raw_jsonb \
         WHERE rtype = 'Observation' \
           AND json_extract(body, '$.subject.reference') = ?1 \
         ORDER BY id ASC LIMIT 50",
        &["Patient/bench-p42"],
        &subj_expected,
    );
    println!(
        "BENCH jsonb_scalar_expr_index (build {ix_ms:.1}ms): jsonb_indexed median={:.1}us (p95={:.1}us)",
        subj_jsonb_indexed.median, subj_jsonb_indexed.p95,
    );

    let t_drop = Instant::now();
    store.drop_schema().await.expect("drop full R5");
    println!("BENCH drop_schema: {:.3}s", t_drop.elapsed().as_secs_f64());
}
