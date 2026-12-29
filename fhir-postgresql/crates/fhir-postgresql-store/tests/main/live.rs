//! Live-database round trip: put every corpus example through PostgreSQL and
//! require the reconstruction to be semantically identical.
//!
//! Live tests. They find their server automatically — see `common::test_db`:
//! FHIR_POSTGRESQL_TEST_DB if set, otherwise the `scripts/db.sh` container if
//! it is listening. A skip is printed, not silent.
//! FHIR_POSTGRESQL_TEST_CORPUS_LIMIT bounds the number of examples (default 400;
//! 0 = unlimited).

use std::path::PathBuf;
use std::sync::Arc;

use fhir_postgresql_map::ShredError;
use fhir_postgresql_store::StoreError;
use serde_json::Value;

use crate::common;

fn spec_root() -> Option<PathBuf> {
    let candidates = [
        std::env::var("FHIR_POSTGRESQL_SPEC_DIR")
            .ok()
            .map(PathBuf::from),
        // This monorepo: the model family carries the specification packages.
        Some(PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fhir/doc/fhir-specifications"
        ))),
    ];
    candidates.into_iter().flatten().find(|p| p.exists())
}

fn corpus_root() -> Option<PathBuf> {
    let candidates = [
        std::env::var("FHIR_POSTGRESQL_CORPUS_DIR")
            .ok()
            .map(PathBuf::from),
        Some(PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/test-corpus"
        ))),
    ];
    candidates.into_iter().flatten().find(|p| p.exists())
}

fn sem_eq(a: &Value, b: &Value, path: &str, diffs: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => {
            for (k, va) in ma {
                match mb.get(k) {
                    Some(vb) => sem_eq(va, vb, &format!("{path}.{k}"), diffs),
                    None => diffs.push(format!("{path}.{k}: missing after round trip")),
                }
            }
            for k in mb.keys() {
                if !ma.contains_key(k) {
                    diffs.push(format!("{path}.{k}: extra after round trip"));
                }
            }
        }
        (Value::Array(aa), Value::Array(ab)) => {
            if aa.len() != ab.len() {
                diffs.push(format!("{path}: array length {} vs {}", aa.len(), ab.len()));
                return;
            }
            for (i, (va, vb)) in aa.iter().zip(ab).enumerate() {
                sem_eq(va, vb, &format!("{path}[{i}]"), diffs);
            }
        }
        (Value::Number(na), Value::Number(nb)) => {
            // jsonb normalizes number spellings (1e2 → 100); compare
            // numerically before declaring a diff.
            if na != nb && !num_eq(&na.to_string(), &nb.to_string()) {
                diffs.push(format!("{path}: {a} vs {b}"));
            }
        }
        _ => {
            if a != b {
                diffs.push(format!("{path}: {a} vs {b}"));
            }
        }
    }
}

/// Decimal-exact numeric comparison of two JSON number literals.
fn num_eq(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> Option<(bool, String, i64)> {
        let s = s.trim();
        let (neg, s) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s),
        };
        let (mant, exp) = match s.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i64>().ok()?),
            None => (s, 0),
        };
        let (int, frac) = match mant.split_once('.') {
            Some((i, f)) => (i, f),
            None => (mant, ""),
        };
        let digits = format!("{int}{frac}");
        let scale = exp - frac.len() as i64;
        let trimmed = digits.trim_start_matches('0');
        let (trimmed, scale) = {
            let t2 = trimmed.trim_end_matches('0');
            let dropped = (trimmed.len() - t2.len()) as i64;
            (t2.to_string(), scale + dropped)
        };
        if trimmed.is_empty() {
            return Some((false, String::new(), 0));
        }
        Some((neg, trimmed, scale))
    }
    matches!((norm(a), norm(b)), (Some(x), Some(y)) if x == y)
}

/// Published examples that violate their own release's minimum cardinality
/// (`V9.1`), which the store now refuses: `(release, file-name fragment,
/// missing path)`. The same four rules as `fhir-postgresql-gen/tests/
/// corpus.rs`, which also proves these round-trip through a map with the
/// flags cleared; a live store cannot be told to skip validation, so here
/// they are skipped, counted, and each rule must match at least one example.
const KNOWN_INVALID: &[(&str, &str, &str)] = &[
    ("r3", "-questionnaire(qs1).json", "item.item.linkId"),
    ("r4", "-questionnaire.json", "item.item.linkId"),
    ("r3", "-extensions-", "base"),
    ("r4", "-extensions-", "base"),
];

/// The TLS-only job has no downloaded corpus. Use the packaged R5 map and
/// require a real write and read on each server configuration (T11.12).
#[tokio::test]
async fn patient_roundtrip() {
    if common::test_db().is_none() {
        return;
    }
    let asset = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-postgresql-map/assets/fhir-postgresql-relmap-r5.json.gz");
    let bytes = std::fs::read(asset).expect("read R5 map");
    let mut map = fhir_postgresql_map::RelMap::from_gz_bytes(&bytes).expect("R5 map");
    map.schema = "live_patient".into();
    map.resources.retain(|name, _| name == "Patient");
    let store = crate::support::connect(map).await;
    store.drop_schema().await.expect("drop");
    assert!(store.init("patient-checksum").await.expect("init"));
    let patient = serde_json::json!({
        "resourceType": "Patient", "id": "roundtrip", "active": true,
        "name": [{"family": "Synthetic"}]
    });
    store.put(&patient).await.expect("put");
    let got = store
        .get("Patient", "roundtrip")
        .await
        .expect("get")
        .expect("stored Patient");
    assert_eq!(got.resource, patient);
}

#[tokio::test]
async fn live_roundtrip_corpus() {
    let Some(_db) = common::test_db() else {
        return;
    };
    let (Some(spec), Some(corpus)) = (spec_root(), corpus_root()) else {
        assert!(
            std::env::var_os("FHIR_POSTGRESQL_REQUIRE_CORPUS").is_none(),
            "spec or corpus missing"
        );
        eprintln!("skipping: spec or corpus missing");
        return;
    };
    let limit = match std::env::var("FHIR_POSTGRESQL_TEST_CORPUS_LIMIT") {
        Ok(raw) => raw
            .parse::<usize>()
            .expect("invalid FHIR_POSTGRESQL_TEST_CORPUS_LIMIT"),
        Err(std::env::VarError::NotPresent) => 400,
        Err(e) => panic!("FHIR_POSTGRESQL_TEST_CORPUS_LIMIT: {e}"),
    };

    let mut failures: Vec<String> = Vec::new();
    let mut total = 0usize;
    let mut bad_ids = 0;
    let mut oversized_decimals = 0;
    let mut missing_ids = 0;
    let mut rule_hits = vec![0usize; KNOWN_INVALID.len()];
    for (cdir, sdir) in [("stu3", "r3"), ("r4", "r4"), ("r5", "r5")] {
        let defs = spec.join(sdir).join("fhir-definitions-json");
        let ex = corpus.join(cdir);
        if !defs.exists() || !ex.exists() {
            assert!(
                std::env::var_os("FHIR_POSTGRESQL_REQUIRE_CORPUS").is_none(),
                "{sdir}: spec or corpus missing"
            );
            continue;
        }
        let map = Arc::new(fhir_postgresql_gen::generate(&defs, sdir).expect("generate"));
        let cfg = fhir_postgresql_store::pg_config(None).expect("pg config");
        let store = fhir_postgresql_store::Store::connect(cfg, map.clone())
            .await
            .expect("connect");
        // Fresh install per version under this test database.
        store.drop_schema().await.expect("drop schema");
        store.init("test-checksum").await.expect("init");

        let mut entries: Vec<_> = std::fs::read_dir(&ex)
            .expect("dir")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        entries.sort();
        if limit > 0 {
            entries.truncate(limit);
        }
        let mut count = 0usize;
        for path in entries {
            let bytes = std::fs::read(&path).expect("read");
            let name = path.file_name().expect("name").to_str().expect("UTF-8");
            let v: Value = serde_json::from_slice(&bytes).expect(name);
            if sdir == "r4" && name == "package-min-ver.json" {
                assert!(v.get("resourceType").is_none());
                continue;
            }
            let rt = v["resourceType"].as_str().expect(name);
            assert!(map.resources.contains_key(rt), "{name}: unmapped {rt}");
            if v["id"].as_str().is_none() {
                assert!(
                    matches!(
                        (sdir, name),
                        ("r4" | "r5", "json-edge-cases.json") | ("r4", "parameters-example.json")
                    ),
                    "{name}: missing id"
                );
                missing_ids += 1;
                continue;
            }
            // M14.33 caps the expanded form at 100 digits. The examples
            // include an exponent of -245 in R4 and +245 in R5.
            if matches!(sdir, "r4" | "r5") && name == "observation-decimal.json" {
                assert!(
                    matches!(store.put(&v).await,
                        Err(StoreError::Shred(ShredError::At {path, msg}))
                        if path == "component.valueQuantity.value"
                            && msg == "the number has too many digits when written without an exponent (M14.33)"
                    ),
                    "{sdir}: expected M14.33 refusal of {name}"
                );
                oversized_decimals += 1;
                continue;
            }
            if sdir == "r4"
                && name
                    == "questionnaireresponse-extensions-QuestionnaireResponse-item-subject.json"
            {
                assert!(
                    matches!(store.put(&v).await,
                        Err(StoreError::Shred(ShredError::At {path, msg}))
                        if path == "id" && msg.contains("R4.6")
                    ),
                    "{name}: expected refusal of overlong id"
                );
                bad_ids += 1;
                continue;
            }
            let put = match store.put(&v).await {
                Ok(p) => p,
                Err(e) => {
                    let msg = e.to_string();
                    let rule = KNOWN_INVALID.iter().position(|(r, frag, path)| {
                        *r == sdir
                            && name.contains(frag)
                            && msg.contains(&format!(
                                "{path}: {}",
                                fhir_postgresql_map::shred::MISSING_REQUIRED
                            ))
                    });
                    if let Some(rule) = rule {
                        rule_hits[rule] += 1;
                    } else {
                        failures.push(format!("[{sdir}] {name}: put: {e}"));
                    }
                    continue;
                }
            };
            let got = match store.get(rt, &put.id).await {
                Ok(Some(g)) => g,
                Ok(None) => {
                    failures.push(format!("[{sdir}] {name}: vanished after put"));
                    continue;
                }
                Err(e) => {
                    failures.push(format!("[{sdir}] {name}: get: {e}"));
                    continue;
                }
            };
            let mut diffs = Vec::new();
            sem_eq(&v, &got.resource, "$", &mut diffs);
            if !diffs.is_empty() {
                diffs.truncate(3);
                failures.push(format!("[{sdir}] {name}: {}", diffs.join(" | ")));
            } else {
                count += 1;
            }
        }
        eprintln!("{sdir}: {count} live round trips");
        total += count;
        if failures.len() > 60 {
            break;
        }
    }
    assert!(total > 0, "no examples ran");
    // A rule that matched nothing excuses nothing; the limit can hide the
    // files a rule names, so only check when the whole corpus ran.
    eprintln!("cardinality refusals: {rule_hits:?}, invalid id refusals: {bad_ids}");
    eprintln!("M14.33 decimal refusals: {oversized_decimals}, missing ids: {missing_ids}");
    let shown: Vec<_> = failures.iter().take(60).cloned().collect();
    assert!(
        failures.is_empty(),
        "{} live round-trip failures:\n{}",
        failures.len(),
        shown.join("\n")
    );
    if limit == 0 {
        assert_eq!(rule_hits, [144, 188, 12, 10]);
        assert_eq!(bad_ids, 1);
        assert_eq!(oversized_decimals, 2);
        assert_eq!(missing_ids, 3);
        assert_eq!(total, 7039);
    }
}
