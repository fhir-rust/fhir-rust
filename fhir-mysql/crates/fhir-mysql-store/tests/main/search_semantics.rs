//! Search semantics against a live server (P6.2, P6.3, P6.5, P6.6, P6.8).
//!
//! Every assertion is on *which resources come back*, not on the SQL text:
//! a predicate that compiles and selects the wrong set is the failure that
//! matters. One schema per test, seeded once and queried many times, because
//! installing InnoDB tables is the slow part.

use std::sync::Arc;

use fhir_mysql_map::model::{RelMap, TargetKind};
use fhir_mysql_store::StoreError;
use fhir_mysql_store::mysql::MySqlStore;
use fhir_mysql_store::mysql_search::SortKey;
use serde_json::{Value, json};

use crate::common;

pub(crate) fn sampled(schema: &str, want: &[&str]) -> RelMap {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mysql-map/assets/fhir-mysql-relmap-r5.json.gz");
    let mut m = RelMap::from_gz_bytes(&std::fs::read(path).expect("asset")).expect("map");
    m.resources.retain(|k, _| want.contains(&k.as_str()));
    assert_eq!(m.resources.len(), want.len(), "{want:?}");
    m.schema = schema.to_string();
    m
}

async fn installed(map: RelMap, seed: &[Value]) -> Option<MySqlStore> {
    let store = MySqlStore::connect(common::dsn()?, Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("search").await.expect("init");
    for r in seed {
        store
            .put(r, &fhir_mysql_store::Audit::default())
            .await
            .expect("seed");
    }
    Some(store)
}

fn pairs(params: &[(&str, &str)]) -> Vec<(String, String)> {
    params
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// The ids a one-parameter search returns, in id order.
async fn ids(store: &MySqlStore, rtype: &str, name: &str, value: &str) -> Vec<String> {
    store
        .search(rtype, &pairs(&[(name, value)]), 100, 0)
        .await
        .unwrap_or_else(|e| panic!("{rtype}?{name}={value}: {e}"))
}

macro_rules! finds {
    ($store:expr, $rtype:expr, $($name:expr, $value:expr => $want:expr;)+) => {$(
        let want: &[&str] = &$want;
        assert_eq!(
            ids(&$store, $rtype, $name, $value).await,
            want,
            "{}?{}={}", $rtype, $name, $value
        );
    )+};
}

/// The refusal message for a search that must not run.
async fn refused(store: &MySqlStore, rtype: &str, name: &str, value: &str) -> String {
    match store.search(rtype, &pairs(&[(name, value)]), 10, 0).await {
        Err(StoreError::Unsupported(m)) => m,
        other => panic!("{rtype}?{name}={value} must be refused, got {other:?}"),
    }
}

fn people() -> Vec<Value> {
    vec![
        json!({"resourceType": "Organization", "id": "org1", "name": "Acme Clinic"}),
        json!({"resourceType": "Organization", "id": "org2", "name": "Beta"}),
        json!({"resourceType": "Patient", "id": "p1", "active": true, "gender": "female",
               "birthDate": "1980-05-05",
               "name": [{"family": "Müller", "given": ["Anna"]}],
               "identifier": [{"system": "urn:mrn", "value": "A1"}],
               "managingOrganization": {"reference": "Organization/org2"},
               "generalPractitioner": [{"reference": "Organization/org1"}]}),
        json!({"resourceType": "Patient", "id": "p2", "active": false, "gender": "male",
               "birthDate": "1990-01-01",
               "name": [{"family": "Smith"}],
               "identifier": [{"value": "A1"}],
               "managingOrganization": {"reference": "Organization/org1"}}),
        json!({"resourceType": "Patient", "id": "p3",
               "name": [{"family": "100%_sure"}],
               "identifier": [{"system": "urn:other", "value": "B2"}],
               "managingOrganization":
                   {"reference": "http://other.example/fhir/Organization/org9"}}),
    ]
}

#[tokio::test]
async fn string_token_reference_and_date_parameters_select_the_right_patients() {
    let map = sampled("fhir_mysql_s_people", &["Patient", "Organization"]);
    let Some(s) = installed(map, &people()).await else {
        return;
    };

    // P6.2 / P6.6: folded prefix by default; `:exact` is the literal string.
    finds!(s, "Patient",
        "family", "mull" => ["p1"];
        "family", "MÜLL" => ["p1"];
        "family", "uller" => [];
        "family:text", "smi" => ["p2"];
        "family:contains", "ULL" => ["p1"];
        "family:exact", "Müller" => ["p1"];
        "family:exact", "Smith" => ["p2"];
        "family:exact", "Müll" => [];
        // LIKE metacharacters in the term are literals, not wildcards.
        "family:contains", "%" => ["p3"];
        "family:contains", "_" => ["p3"];
        "family:contains", "0%_s" => ["p3"];
        "name", "anna" => ["p1"];
        "family", "smith,mull" => ["p1", "p2"];
        "family", "" => ["p1", "p2", "p3"];
    );

    // Token: system|code, |code, system|, bare code.
    finds!(s, "Patient",
        "identifier", "A1" => ["p1", "p2"];
        "identifier", "urn:mrn|A1" => ["p1"];
        "identifier", "|A1" => ["p2"];
        "identifier", "urn:mrn|" => ["p1"];
        "identifier", "urn:mrn|B2" => [];
        "gender", "male" => ["p2"];
        "gender", "|male" => ["p2"];
        // A bare code element has no system, so a qualified token matches nothing.
        "gender", "urn:x|male" => [];
        "active", "true" => ["p1"];
        "active", "false" => ["p2"];
        "active", "|true" => ["p1"];
        // Must not be coerced to false by the TINYINT column.
        "active", "yes" => [];
    );

    // P6.2 date prefixes on a day-precision element.
    finds!(s, "Patient",
        "birthdate", "1980" => ["p1"];
        "birthdate", "1980-05" => ["p1"];
        "birthdate", "eq1980-05-05" => ["p1"];
        "birthdate", "ne1980-05-05" => ["p2"];
        "birthdate", "lt1990-01-01" => ["p1"];
        "birthdate", "le1990-01-01" => ["p1", "p2"];
        "birthdate", "gt1980-05-05" => ["p2"];
        "birthdate", "ge1980-05-05" => ["p1", "p2"];
        "birthdate", "sa1980-05-05" => ["p2"];
        "birthdate", "eb1990-01-01" => ["p1"];
        "birthdate", "1980,1990" => ["p1", "p2"];
    );

    // References: Type/id, bare id, :Type, URL, and the never-matching shapes.
    finds!(s, "Patient",
        "organization", "Organization/org1" => ["p2"];
        "organization", "org1" => ["p2"];
        "organization:Organization", "org2" => ["p1"];
        "organization:Patient", "org1" => [];
        "organization", "Patient/org1" => [];
        "organization", "http://other.example/fhir/Organization/org9" => ["p3"];
        "general-practitioner", "Organization/org1" => ["p1"];
    );

    // Chains, through a base-table reference and through a child-table one.
    finds!(s, "Patient",
        "organization:Organization.name", "acme" => ["p2"];
        "organization:Organization.name", "beta" => ["p1"];
        "organization:Organization.name:exact", "Beta" => ["p1"];
        "organization:Organization.name", "nobody" => [];
        "general-practitioner:Organization.name", "acme" => ["p1"];
        "general-practitioner:Organization.name", "beta" => [];
        // A type the parameter cannot point at matches nothing.
        "organization:Patient.family", "smith" => [];
    );

    // _id and _lastUpdated.
    finds!(s, "Patient",
        "_id", "p2" => ["p2"];
        "_id", "p3,p1" => ["p1", "p3"];
        "_lastUpdated", "gt2000-01-01" => ["p1", "p2", "p3"];
        "_lastUpdated", "lt2000-01-01" => [];
    );

    // Parameters AND together.
    let both = s
        .search(
            "Patient",
            &pairs(&[("identifier", "A1"), ("birthdate", "gt1985")]),
            100,
            0,
        )
        .await
        .expect("and");
    assert_eq!(both, ["p2"]);

    s.drop_schema().await.expect("drop");
}

/// P6.2: `:exact` is the literal string, and token and uri values are
/// case-sensitive identifiers, although the columns themselves are `TEXT` under
/// the case- and accent-insensitive table default.
#[tokio::test]
async fn exact_token_and_uri_matching_is_case_and_accent_sensitive() {
    let map = sampled(
        "fhir_mysql_s_case",
        &["Patient", "Organization", "ValueSet"],
    );
    let mut seed = people();
    seed.push(
        json!({"resourceType": "ValueSet", "id": "v1", "status": "active",
                     "url": "http://example.org/vs/A"}),
    );
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Patient",
        "family:exact", "muller" => [];
        "family:exact", "SMITH" => [];
        "identifier", "a1" => [];
        "gender", "MALE" => [];
    );
    finds!(s, "ValueSet", "url", "http://example.org/vs/a" => [];);
    s.drop_schema().await.expect("drop");
}

/// P6.5: what this port cannot answer is refused, never silently ignored or
/// reinterpreted.
#[tokio::test]
async fn unanswerable_searches_are_refused_by_name() {
    let map = sampled("fhir_mysql_s_refuse", &["Patient", "Organization"]);
    let Some(s) = installed(map, &people()).await else {
        return;
    };
    for (name, value, says) in [
        ("nonesuch", "x", "unsupported search parameter"),
        ("family:bogus", "x", ":bogus"),
        ("gender:not", "male", ":not"),
        ("birthdate:missing", "true", ":missing"),
        ("email", "a@b", "is not supported"),
        ("_id:exact", "p1", "modifier or chain"),
        ("_lastUpdated.x", "2020", "modifier or chain"),
        ("birthdate", "ap1980", "date prefix"),
        ("birthdate", "yesterday", "invalid date value"),
        ("_lastUpdated", "soon", "invalid date value"),
        ("organization:identifier", "x", ":identifier"),
        ("organization:Patient", "urn:uuid:1", "cannot be combined"),
        ("organization.name", "acme", "needs an explicit type"),
        (
            "nonesuch:Organization.name",
            "x",
            "unsupported search parameter",
        ),
        ("organization:Nope.name", "x", "unknown chain target"),
        (
            "gender:Organization.name",
            "x",
            "is not a reference parameter",
        ),
        (
            "organization:Organization.partof:Organization.name",
            "x",
            "deeper than one hop",
        ),
        ("organization:Organization.nonesuch", "x", "nonesuch"),
    ] {
        let msg = refused(&s, "Patient", name, value).await;
        assert!(msg.contains(says), "{name}={value}: {msg}");
    }
    assert!(matches!(
        s.search("Nonesuch", &[], 10, 0).await,
        Err(StoreError::Unsupported(m)) if m.contains("unknown resource type")
    ));
    for code in ["nonesuch", "family"] {
        let sort = [SortKey {
            code: code.into(),
            descending: false,
        }];
        let err = s
            .search_full("Patient", &[], 10, 0, &sort, false)
            .await
            .expect_err("unsortable");
        assert!(
            matches!(&err, StoreError::Unsupported(m) if m.contains(code)),
            "{code}: {err}"
        );
    }
    s.drop_schema().await.expect("drop");
}

/// P6.3: ordering, paging, keyset cursor and `_total`.
#[tokio::test]
async fn sorting_paging_and_totals() {
    let map = sampled("fhir_mysql_s_sort", &["Patient", "Organization"]);
    let Some(s) = installed(map, &people()).await else {
        return;
    };
    // Nulls sort after values in both directions.
    for (code, descending, want) in [
        ("birthdate", false, ["p1", "p2", "p3"]),
        ("birthdate", true, ["p2", "p1", "p3"]),
        ("_id", true, ["p3", "p2", "p1"]),
        ("gender", false, ["p1", "p2", "p3"]),
        ("gender", true, ["p2", "p1", "p3"]),
        ("organization", false, ["p2", "p1", "p3"]),
        // Seeded in id order, so write time ascends with id.
        ("_lastUpdated", true, ["p3", "p2", "p1"]),
    ] {
        let sort = [SortKey {
            code: code.into(),
            descending,
        }];
        let page = s
            .search_full("Patient", &[], 10, 0, &sort, false)
            .await
            .expect(code);
        assert_eq!(page.ids, want, "sort {code} desc={descending}");
        assert_eq!(page.total, None, "no total was asked for");
    }

    assert_eq!(
        s.search("Patient", &[], 2, 0).await.expect("page 1"),
        ["p1", "p2"]
    );
    assert_eq!(
        s.search("Patient", &[], 2, 2).await.expect("page 2"),
        ["p3"]
    );

    let page = s
        .search_full("Patient", &pairs(&[("identifier", "A1")]), 1, 0, &[], true)
        .await
        .expect("total");
    assert_eq!(page.ids, ["p1"]);
    assert_eq!(
        page.total,
        Some(2),
        "_total counts every match, not the page"
    );

    // The cursor narrows the page but never the count, with and without a filter.
    let page = s
        .search_page("Patient", &[], 10, 0, &[], true, Some("p1"))
        .await
        .expect("cursor");
    assert_eq!(page.ids, ["p2", "p3"]);
    assert_eq!(page.total, Some(3));
    let page = s
        .search_page(
            "Patient",
            &pairs(&[("identifier", "A1")]),
            10,
            0,
            &[],
            true,
            Some("p1"),
        )
        .await
        .expect("cursor + filter");
    assert_eq!(page.ids, ["p2"]);
    assert_eq!(page.total, Some(2));
    s.drop_schema().await.expect("drop");
}

fn observations() -> Vec<Value> {
    let q = |id: &str, subject: &str, value: Value, code: &str| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"},
               "subject": {"reference": subject},
               "valueQuantity": {"value": value,
                                 "system": "http://unitsofmeasure.org", "code": code}})
    };
    vec![
        json!({"resourceType": "Patient", "id": "p1", "birthDate": "1980-01-01",
               "name": [{"family": "Müller"}]}),
        json!({"resourceType": "Patient", "id": "p2", "birthDate": "1995-01-01",
               "name": [{"family": "Smith"}]}),
        q("o1", "Patient/p1", json!(5.04), "mg"),
        q("o2", "Patient/p2", json!(5.2), "g"),
        q("o3", "Group/g1", json!(100), "mg"),
    ]
}

#[tokio::test]
async fn quantities_compare_numerically_with_precision_and_units() {
    let map = sampled("fhir_mysql_s_qty", &["Observation", "Patient"]);
    let Some(s) = installed(map, &observations()).await else {
        return;
    };
    finds!(s, "Observation",
        // `5.0` stands for [4.95, 5.05).
        "value-quantity", "5.0" => ["o1"];
        "value-quantity", "ne5.0" => ["o2", "o3"];
        // Text order would put "100" before "9".
        "value-quantity", "gt9" => ["o3"];
        "value-quantity", "lt9" => ["o1", "o2"];
        "value-quantity", "ge5.2" => ["o2", "o3"];
        "value-quantity", "le5.2" => ["o1", "o2"];
        // Exponent notation means its value.
        "value-quantity", "lt1e1" => ["o1", "o2"];
        "value-quantity", "gt1E1" => ["o3"];
        // Outside DECIMAL(65,30): compared as a double.
        "value-quantity", "lt1e40" => ["o1", "o2", "o3"];
        "value-quantity", "gt1e40" => [];
        "value-quantity", "gt1|http://unitsofmeasure.org|mg" => ["o1", "o3"];
        "value-quantity", "gt1||g" => ["o2"];
        "value-quantity", "gt1|http://unitsofmeasure.org" => ["o1", "o2", "o3"];
        "value-quantity", "gt1|urn:other|mg" => [];
    );
    for bad in ["abc", "gtNaN"] {
        let msg = refused(&s, "Observation", "value-quantity", bad).await;
        assert!(msg.contains("invalid number"), "{msg}");
    }

    finds!(s, "Observation",
        "subject", "Patient/p1" => ["o1"];
        "subject", "p2" => ["o2"];
        "subject:Patient", "p2" => ["o2"];
        "subject", "Group/g1" => ["o3"];
        "patient", "p1" => ["o1"];
        // Chain from a base reference into a child-table string.
        "subject:Patient.family", "muller" => ["o1"];
        "subject:Patient.birthdate", "gt1990" => ["o2"];
        "patient:Patient.family", "smith" => ["o2"];
    );
    let page = s
        .search_full(
            "Observation",
            &pairs(&[("subject:Patient.family", "smith"), ("status", "final")]),
            10,
            0,
            &[SortKey {
                code: "value-quantity".into(),
                descending: false,
            }],
            true,
        )
        .await
        .expect("chain + total");
    assert_eq!((page.ids, page.total), (vec!["o2".to_string()], Some(1)));
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn numbers_and_uris() {
    let ra = |id: &str, probs: &[f64]| {
        let predictions: Vec<Value> = probs
            .iter()
            .map(|p| json!({"probabilityDecimal": p}))
            .collect();
        json!({"resourceType": "RiskAssessment", "id": id, "status": "final",
               "subject": {"reference": "Patient/x"}, "prediction": predictions})
    };
    let map = sampled("fhir_mysql_s_num", &["RiskAssessment", "ValueSet"]);
    let seed = [
        ra("r1", &[0.5]),
        ra("r2", &[0.05]),
        ra("r3", &[0.9, 0.1]),
        json!({"resourceType": "ValueSet", "id": "v1", "status": "active",
               "url": "http://example.org/vs/A"}),
        json!({"resourceType": "ValueSet", "id": "v2", "status": "active",
               "url": "http://example.org/vs/B"}),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "RiskAssessment",
        "probability", "0.50" => ["r1"];
        "probability", "gt0.4" => ["r1", "r3"];
        "probability", "lt0.08" => ["r2"];
        "probability", "ge0.9" => ["r3"];
        "probability", "le0.05" => ["r2"];
        "probability", "gt8e-1" => ["r3"];
    );
    let msg = refused(&s, "RiskAssessment", "probability", "high").await;
    assert!(msg.contains("invalid number"), "{msg}");

    finds!(s, "ValueSet",
        "url", "http://example.org/vs/A" => ["v1"];
        "url", "http://example.org/vs/B" => ["v2"];
        "url", "http://example.org/vs" => [];
        "url:below", "http://example.org/vs" => ["v1", "v2"];
        "url:below", "http://example.org/vs/" => ["v1", "v2"];
        "url:below", "http://example.org/vs/A" => ["v1"];
        "url:below", "http://example.org/v" => [];
        "url:below", "HTTP://EXAMPLE.ORG/VS" => [];
    );
    let page = s
        .search_full(
            "ValueSet",
            &[],
            10,
            0,
            &[SortKey {
                code: "url".into(),
                descending: true,
            }],
            false,
        )
        .await
        .expect("sort by uri");
    assert_eq!(page.ids, ["v2", "v1"]);
    s.drop_schema().await.expect("drop");
}

fn encounters() -> Vec<Value> {
    let e = |id: &str, period: Value| {
        json!({"resourceType": "Encounter", "id": id, "status": "completed",
               "actualPeriod": period})
    };
    vec![
        e(
            "closed",
            json!({"start": "2020-01-10", "end": "2020-01-20"}),
        ),
        e("open", json!({"start": "2021-06-01"})),
    ]
}

/// P6.2 date prefixes against a Period, including an open end.
#[tokio::test]
async fn date_prefixes_against_a_period() {
    let map = sampled("fhir_mysql_s_period", &["Encounter"]);
    let Some(s) = installed(map, &encounters()).await else {
        return;
    };
    finds!(s, "Encounter",
        "date", "2020-01" => ["closed"];
        "date", "2019" => [];
        "date", "ne2020-01" => ["open"];
        "date", "lt2020-01-15" => ["closed"];
        "date", "le2020-01-10" => ["closed"];
        "date", "gt2020-01-15" => ["closed", "open"];
        "date", "gt2020-02" => ["open"];
        "date", "ge2020-01-20" => ["closed", "open"];
        "date", "sa2020-01-15" => ["open"];
        "date", "sa2020-01-05" => ["closed", "open"];
        "date", "eb2020-02" => ["closed"];
        // An open end is never "ends before".
        "date", "eb2030" => ["closed"];
    );
    s.drop_schema().await.expect("drop");
}

/// FHIR: a Period without a `start` extends indefinitely into the past, so it
/// lies (partly) before any date.
#[tokio::test]
async fn a_period_with_no_start_extends_into_the_past() {
    let map = sampled("fhir_mysql_s_nostart", &["Encounter"]);
    let seed = [json!({"resourceType": "Encounter", "id": "nostart",
                       "status": "completed", "actualPeriod": {"end": "2019-03-01"}})];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Encounter",
        "date", "lt2021" => ["nostart"];
        "date", "le2021" => ["nostart"];
        "date", "2019-02" => ["nostart"];
    );
    s.drop_schema().await.expect("drop");
}

/// FHIR: `end: "2018-02"` includes the whole of February.
#[tokio::test]
async fn a_partial_period_end_covers_its_whole_precision() {
    let map = sampled("fhir_mysql_s_partend", &["Encounter"]);
    let seed = [
        json!({"resourceType": "Encounter", "id": "feb", "status": "completed",
                       "actualPeriod": {"start": "2018-01", "end": "2018-02"}}),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Encounter",
        "date", "2018-02-15" => ["feb"];
        "date", "ge2018-02-15" => ["feb"];
    );
    s.drop_schema().await.expect("drop");
}

/// A map generated before folding existed has no `_norm` companions; string
/// search falls back to the stored column and must still honour modifiers and
/// escape metacharacters.
#[tokio::test]
async fn string_search_on_a_map_without_folded_columns() {
    let mut map = sampled("fhir_mysql_s_legacy", &["Patient", "Organization"]);
    for rm in map.resources.values_mut() {
        for t in &mut rm.tables {
            let norm: Vec<String> = t.norm_cols.iter().map(|(_, d)| d.clone()).collect();
            t.cols.retain(|c| !norm.contains(&c.name));
            t.norm_cols.clear();
        }
        for def in &mut rm.search {
            for target in &mut def.targets {
                if let TargetKind::Str { norm, .. } = &mut target.kind {
                    *norm = None;
                }
            }
        }
    }
    let Some(s) = installed(map, &people()).await else {
        return;
    };
    finds!(s, "Patient",
        "family", "Smi" => ["p2"];
        "family", "mith" => [];
        "family:text", "Smi" => ["p2"];
        "family:contains", "mit" => ["p2"];
        "family:contains", "%" => ["p3"];
        "family", "100_" => [];
        "family:exact", "Smith" => ["p2"];
        "family:exact", "Smit" => [];
    );
    let msg = refused(&s, "Patient", "family:bogus", "x").await;
    assert!(msg.contains(":bogus"), "{msg}");
    s.drop_schema().await.expect("drop");
}

/// P6.2: every prefix against closed, open-ended, open-started and absent
/// Periods. An absent value matches no prefix, `ne` included.
#[tokio::test]
async fn every_date_prefix_treats_open_and_absent_periods_correctly() {
    let map = sampled("fhir_mysql_s_open", &["Encounter"]);
    let mut seed = encounters();
    seed.push(json!({"resourceType": "Encounter", "id": "nostart",
                     "status": "completed", "actualPeriod": {"end": "2019-03-01"}}));
    seed.push(json!({"resourceType": "Encounter", "id": "absent", "status": "completed"}));
    seed.push(
        json!({"resourceType": "Encounter", "id": "hollow", "status": "completed",
                     "actualPeriod": {"extension": [
                         {"url": "http://example.org/x", "valueBoolean": true}]}}),
    );
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Encounter",
        "date", "2020-01-15" => ["closed"];
        "date", "ne2020-01-15" => ["nostart", "open"];
        "date", "lt2020-01-15" => ["closed", "nostart"];
        "date", "le2020-01-15" => ["closed", "nostart"];
        "date", "gt2020-01-15" => ["closed", "open"];
        "date", "ge2020-01-15" => ["closed", "open"];
        "date", "sa2020-01-15" => ["open"];
        "date", "eb2020-01-15" => ["nostart"];
        "date", "2018" => ["nostart"];
        "date", "ne2018" => ["closed", "open"];
        "date", "lt2018" => ["nostart"];
        "date", "le2018" => ["nostart"];
        "date", "gt2018" => ["closed", "nostart", "open"];
        "date", "ge2018" => ["closed", "nostart", "open"];
        "date", "sa2018" => ["closed", "open"];
        "date", "eb2018" => [];
    );
    s.drop_schema().await.expect("drop");
}

/// A partial `Period.end` lasts to the end of its year, month or day, and the
/// last representable year does not overflow into "no end".
#[tokio::test]
async fn partial_period_ends_of_every_precision() {
    let e = |id: &str, end: &str| {
        json!({"resourceType": "Encounter", "id": id, "status": "completed",
               "actualPeriod": {"start": "2017-01-01", "end": end}})
    };
    let map = sampled("fhir_mysql_s_precend", &["Encounter"]);
    let seed = [
        e("day", "2018-02-15"),
        e("instant", "2018-02-15T00:00:00Z"),
        e("last", "9999-12"),
        e("month", "2018-02"),
        e("year", "2018"),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Encounter",
        "date", "ge2018-02-15T12:00:00Z" => ["day", "last", "month", "year"];
        "date", "gt2018-02-15" => ["last", "month", "year"];
        "date", "2018-06" => ["last", "year"];
        "date", "ne2018-06" => ["day", "instant", "month"];
        "date", "eb2018-03" => ["day", "instant", "month"];
        "date", "eb2019" => ["day", "instant", "month", "year"];
    );
    s.drop_schema().await.expect("drop");
}

/// FHIR escaping: `\,` is a literal comma, not an OR separator.
#[tokio::test]
async fn an_escaped_comma_is_part_of_the_value() {
    let p = |id: &str, family: &str, code: &str| {
        json!({"resourceType": "Patient", "id": id, "name": [{"family": family}],
               "identifier": [{"system": "urn:mrn", "value": code}]})
    };
    let map = sampled("fhir_mysql_s_comma", &["Patient", "ValueSet"]);
    let seed = [
        p("p1", "Smith, Jr", "a,b"),
        p("p2", "Smith", "a"),
        p("p3", " Jr", "b"),
        p("p4", r"back\slash", "c"),
        json!({"resourceType": "ValueSet", "id": "v1", "status": "active",
               "url": "http://example.org/vs/a,b"}),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Patient",
        "family:exact", r"Smith\, Jr" => ["p1"];
        "family", r"smith\, j" => ["p1"];
        "family:contains", r"h\, J" => ["p1"];
        "family:exact", r"Smith\, Jr,Smith" => ["p1", "p2"];
        "family:exact", r"back\\slash" => ["p4"];
        "identifier", r"a\,b" => ["p1"];
        "identifier", r"urn:mrn|a\,b" => ["p1"];
        "identifier", "a,b" => ["p2", "p3"];
        "_id", r"p1\,p2" => [];
    );
    finds!(s, "ValueSet", "url", r"http://example.org/vs/a\,b" => ["v1"];);
    let msg = refused(&s, "Patient", "_lastUpdated", r"2020\,2021").await;
    assert!(msg.contains("invalid date"), "{msg}");
    s.drop_schema().await.expect("drop");
}

/// P6.3: a quantity or number sorts by value, not by its text.
#[tokio::test]
async fn sorting_numbers_and_quantities_is_numeric() {
    let map = sampled("fhir_mysql_s_numsort", &["Observation"]);
    let mut seed = Vec::new();
    for (id, v) in [("a", 10), ("b", 9), ("c", 100)] {
        seed.push(
            json!({"resourceType": "Observation", "id": id, "status": "final",
                         "code": {"text": "x"}, "valueQuantity": {"value": v}}),
        );
    }
    seed.push(
        json!({"resourceType": "Observation", "id": "d", "status": "final",
                     "code": {"text": "x"}}),
    );
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    for (descending, want) in [(false, ["b", "a", "c", "d"]), (true, ["c", "a", "b", "d"])] {
        let sort = [SortKey {
            code: "value-quantity".into(),
            descending,
        }];
        let page = s
            .search_full("Observation", &[], 10, 0, &sort, false)
            .await
            .expect("sort");
        assert_eq!(page.ids, want, "descending={descending}");
    }
    s.drop_schema().await.expect("drop");
}

/// P6.2: reference ids, URLs, quantity units and chained joins compare
/// exactly. `Patient/A` must never return `Patient/a`'s records, and `Mg`
/// (megagram) is not `mg`.
#[tokio::test]
async fn identifiers_compare_exactly_and_strings_stay_insensitive() {
    let patient = |id: &str, family: &str| json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]});
    let obs = |id: &str, subject: &str, unit: &str| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"}, "subject": {"reference": subject},
               "valueQuantity": {"value": 1, "system": "urn:u", "code": unit}})
    };
    let map = sampled("fhir_mysql_s_exactid", &["Observation", "Patient"]);
    let seed = [
        patient("a", "Müller"),
        patient("A", "Smith"),
        obs("o1", "Patient/a", "mg"),
        obs("o2", "Patient/A", "Mg"),
        obs("o3", "http://x.example/Patient/q", "mg"),
        obs("o4", "Patient/b", "mg"),
        patient("B", "Jones"),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Observation",
        "subject", "Patient/a" => ["o1"];
        "subject", "Patient/A" => ["o2"];
        "subject", "a" => ["o1"];
        "subject:Patient", "A" => ["o2"];
        "patient", "A" => ["o2"];
        "subject", "http://x.example/Patient/q" => ["o3"];
        "subject", "http://x.example/patient/Q" => [];
        "value-quantity", "1|urn:u|mg" => ["o1", "o3", "o4"];
        "value-quantity", "1|urn:u|Mg" => ["o2"];
        "value-quantity", "1|URN:U" => [];
        // The chain join must not cross from `Patient/b` to `Patient/B`.
        "subject:Patient.family", "jones" => [];
        "subject:Patient.family", "muller" => ["o1"];
        "subject:Patient.family", "SMITH" => ["o2"];
        "subject:Patient.family:exact", "smith" => [];
    );
    finds!(s, "Patient",
        "family", "MULLER" => ["a"];
        "family:contains", "ULL" => ["a"];
        "family:exact", "Müller" => ["a"];
        "family:exact", "MÜLLER" => [];
        "_id", "a" => ["a"];
        "_id", "A" => ["A"];
    );
    s.drop_schema().await.expect("drop");
}

/// `[` is a wildcard in SQL Server's `LIKE`, not in MySQL's: pin that.
#[tokio::test]
async fn a_bracket_in_a_string_search_is_literal() {
    let map = sampled("fhir_mysql_s_bracket", &["Patient"]);
    let seed = [
        json!({"resourceType": "Patient", "id": "p1", "name": [{"family": "x[ab]y"}]}),
        json!({"resourceType": "Patient", "id": "p2", "name": [{"family": "xay"}]}),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Patient",
        "family", "x[ab]" => ["p1"];
        "family:contains", "[ab]" => ["p1"];
    );
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_money_search_honours_its_system_and_code() {
    let map = sampled("fm_money", &["Invoice"]);
    let Some(store) = installed(
        map,
        &["usd", "eur"].map(|id| {
            json!({"resourceType": "Invoice", "id": id, "status": "issued",
               "totalGross": {"value": 100, "currency": id.to_uppercase()}})
        }),
    )
    .await
    else {
        return;
    };
    // A Money element has no system column: its currency is a code in ISO 4217,
    // so that system is implied and any other matches nothing (P6.2f).
    for (query, want) in [
        ("100", &["eur", "usd"][..]),
        ("100|urn:iso:std:iso:4217|USD", &["usd"]),
        ("100|urn:iso:std:iso:4217|EUR", &["eur"]),
        ("100|urn:iso:std:iso:4217|", &["eur", "usd"]),
        ("100||USD", &["usd"]),
        ("100|http://unitsofmeasure.org|USD", &[]),
        ("100|http://unitsofmeasure.org|", &[]),
    ] {
        assert_eq!(
            ids(&store, "Invoice", "totalgross", query).await,
            want,
            "totalgross={query}"
        );
    }
}

/// P6.3b: a search needing more bound values than the engine takes is refused,
/// naming the limit; one within it is served.
#[tokio::test]
async fn a_search_too_big_for_the_engine_is_refused() {
    let map = sampled("fm_bindlimit", &["Patient"]);
    let Some(store) = installed(map, &[json!({"resourceType": "Patient", "id": "a"})]).await else {
        return;
    };
    let ids = |n: usize| vec![("_id".to_string(), vec!["a"; n].join(","))];
    let page = store
        .search_page("Patient", &ids(65533), 10, 0, &[], true, None)
        .await
        .expect("65533 values");
    assert_eq!((page.ids.len(), page.total), (1, Some(1)), "65533 values");
    match store
        .search_page("Patient", &ids(65534), 10, 0, &[], true, None)
        .await
    {
        Err(StoreError::Unsupported(msg)) => {
            assert!(msg.contains("65535"), "{msg}");
            assert!(!msg.contains("SELECT"), "{msg}");
        }
        other => panic!("should be refused, got {:?}", other.map(|o| o.ids)),
    }
}

/// F-119: a point value with year, month or day precision covers that whole
/// span. `eq` means contained in the searched range; `gt`, `ge` and `eb`
/// use the end of the stored span.
#[tokio::test]
async fn partial_precision_point_dates_cover_their_span() {
    let born = |id: &str, d: &str| json!({"resourceType": "Patient", "id": id, "birthDate": d, "deceasedDateTime": d});
    let seed = [
        born("y", "2018"),
        born("m", "2018-06"),
        born("d", "2018-06-15"),
        born("n", "2019-01-01"),
    ];
    let Some(s) = installed(sampled("fm_partial_point", &["Patient"]), &seed).await else {
        return;
    };
    for (q, want) in [
        ("2018", &["d", "m", "y"][..]),
        ("2018-06", &["d", "m"]),
        ("2018-06-15", &["d"]),
        ("2018-01-01", &[]),
        ("ne2018-06", &["n", "y"]),
        ("gt2018-06", &["n", "y"]),
        ("gt2018-05", &["d", "m", "n", "y"]),
        ("ge2018-07", &["n", "y"]),
        ("eb2019", &["d", "m", "y"]),
        ("eb2018-07", &["d", "m"]),
        ("lt2018-06", &["y"]),
        ("sa2018-06", &["n"]),
    ] {
        for name in ["birthdate", "death-date"] {
            let mut found = ids(&s, "Patient", name, q).await;
            found.sort();
            assert_eq!(found, want, "{name}={q}");
        }
    }
    // A search value with a time is narrower than a stored day: the day is
    // not inside it, and starts before it (audit of 2026-12-07, finding 2).
    for (q, want) in [
        ("2018-06-15T12:00:00Z", &[][..]),
        ("ne2018-06-15T12:00:00Z", &["d", "m", "n", "y"]),
        ("lt2018-06-15T12:00:00Z", &["d", "m", "y"]),
        ("le2018-06-15T12:00:00Z", &["d", "m", "y"]),
        ("gt2018-06-15T12:00:00Z", &["d", "m", "n", "y"]),
        ("ge2018-06-15T12:00:00Z", &["d", "m", "n", "y"]),
        ("sa2018-06-15T12:00:00Z", &["n"]),
        ("eb2018-06-15T12:00:00Z", &[]),
        ("lt2018-06-15T00:00:00Z", &["m", "y"]),
        ("ge2018-06-16T00:00:00Z", &["m", "n", "y"]),
        ("2018-06-16T00:30:00+02:00", &[]),
        ("lt2018-06-16T00:30:00+02:00", &["d", "m", "y"]),
        ("gt2018-06-16T00:30:00+02:00", &["d", "m", "n", "y"]),
    ] {
        for name in ["birthdate", "death-date"] {
            let mut found = ids(&s, "Patient", name, q).await;
            found.sort();
            assert_eq!(found, want, "{name}={q}");
        }
    }
    s.drop_schema().await.expect("drop");
}

/// F-103 / L15 / L15a / L8 / L9: multilingual folding across voiced/unvoiced
/// kana (NFC vs NFD), Latin diacritics/expansions, non-Latin scripts without
/// romanisation, Turkish casing, literal `:exact` matching, and codepoint-exact
/// reconstruction.
#[tokio::test]
async fn l15a_multilingual_search_and_reconstruction() {
    let cases_seed: [(&str, &str); 11] = [
        ("ga", "\u{304C}"),
        ("ka", "\u{304B}"),
        ("ka-comb", "\u{304B}\u{3099}"),
        ("aero", "Ærø"),
        ("munoz", "Muñoz"),
        ("greek", "Όμηρος"),
        ("cyrillic", "Йошкар"),
        ("han", "漢字"),
        ("hangul", "\u{AC00}"),
        ("turkish-cap", "\u{0130}zmir"),
        ("turkish-dotless", "\u{0131}rmak"),
    ];
    let docs: Vec<Value> = cases_seed
        .iter()
        .map(|(id, family)| json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}))
        .collect();
    let map = sampled("fhir_mysql_s_l15a", &["Patient"]);
    let Some(s) = installed(map, &docs).await else {
        return;
    };

    let queries: [(&str, &str, &[&str]); 23] = [
        ("family", "\u{304C}", &["ga", "ka", "ka-comb"]),
        ("family", "\u{304B}", &["ga", "ka", "ka-comb"]),
        ("family", "\u{304B}\u{3099}", &["ga", "ka", "ka-comb"]),
        ("family:exact", "\u{304C}", &["ga"]),
        ("family:exact", "\u{304B}", &["ka"]),
        ("family:exact", "\u{304B}\u{3099}", &["ka-comb"]),
        ("family", "aero", &["aero"]),
        ("family:exact", "aero", &[]),
        ("family:exact", "Ærø", &["aero"]),
        ("family", "munoz", &["munoz"]),
        ("family:exact", "Muñoz", &["munoz"]),
        ("family", "ομηρος", &["greek"]),
        ("family", "omhros", &[]),
        ("family", "иошкар", &["cyrillic"]),
        ("family", "ioshkar", &[]),
        ("family", "漢字", &["han"]),
        ("family", "hanzi", &[]),
        ("family", "\u{AC00}", &["hangul"]),
        ("family", "\u{1100}\u{1161}", &["hangul"]),
        ("family:exact", "\u{AC00}", &["hangul"]),
        ("family:exact", "\u{1100}\u{1161}", &[]),
        ("family", "izmir", &["turkish-cap"]),
        ("family", "irmak", &["turkish-dotless"]),
    ];
    for (param, query, want) in queries {
        let mut found = ids(&s, "Patient", param, query).await;
        found.sort();
        assert_eq!(found, want, "{param}={query}");
    }
    for (id, expected_family) in cases_seed {
        let got = s.get("Patient", id).await.expect("get").expect("present");
        let got_family = got["name"][0]["family"]
            .as_str()
            .expect("reconstructed family string");
        assert_eq!(
            got_family.chars().collect::<Vec<_>>(),
            expected_family.chars().collect::<Vec<_>>(),
            "codepoint-exact reconstruction for {id}"
        );
    }
    s.drop_schema().await.expect("drop");
}

/// `P6.2g`: `\|`, `\$`, and `\\` stand for the literal character rather than
/// acting as separators or escape prefixes.
#[tokio::test]
async fn escaped_separators_are_literal() {
    let patient = |id: &str, system: &str, value: &str, family: &str| {
        json!({
            "resourceType": "Patient",
            "id": id,
            "identifier": [{"system": system, "value": value}],
            "name": [{"family": family}]
        })
    };
    let docs = [
        patient("pipe", "http://s", "a|b", "A|B"),
        patient("slash", r"http://s\", "b", "C$D"),
        patient("plain", "http://s", "a", "E"),
        json!({
            "resourceType": "Observation",
            "id": "o",
            "status": "final",
            "code": {"text": "x"},
            "valueQuantity": {"value": 5, "system": "http://u", "code": "m|g"}
        }),
    ];
    let map = sampled("fhir_mysql_s_p62g", &["Patient", "Observation"]);
    let Some(s) = installed(map, &docs).await else {
        return;
    };

    for (rtype, param, query, want) in [
        ("Patient", "identifier", r"http://s|a\|b", &["pipe"][..]),
        ("Patient", "identifier", r"a\|b", &["pipe"]),
        ("Patient", "identifier", r"http://s\\|b", &["slash"]),
        ("Patient", "identifier", r"http://s\\|", &["slash"]),
        ("Patient", "identifier", r"http://s|a", &["plain"]),
        ("Patient", "identifier", r"a\|b,a", &["pipe", "plain"]),
        ("Patient", "family", r"A\|B", &["pipe"]),
        ("Patient", "family:contains", r"A\|B", &["pipe"]),
        ("Patient", "family", r"C\$D", &["slash"]),
        ("Observation", "value-quantity", r"5|http://u|m\|g", &["o"]),
    ] {
        let mut found = ids(&s, rtype, param, query).await;
        found.sort();
        assert_eq!(found, want, "{rtype}?{param}={query}");
    }
    s.drop_schema().await.expect("drop");
}

/// The last year a date can hold ends like any other, for a single date and for
/// a Period, at every precision (`P6.2`).
#[tokio::test]
async fn dates_in_the_year_9999_are_found() {
    let map = sampled("fhir_mysql_s_9999", &["Patient", "Encounter"]);
    let born =
        |id: &str, date: &str| json!({"resourceType": "Patient", "id": id, "birthDate": date});
    let stay = |id: &str, end: &str| {
        json!({"resourceType": "Encounter", "id": id, "status": "completed",
               "actualPeriod": {"start": "2020-01-01", "end": end}})
    };
    let seed = [
        born("day", "9999-12-31"),
        born("month", "9999-12"),
        born("now", "1990-05-05"),
        born("year", "9999"),
        stay("day", "9999-12-31"),
        stay("month", "9999-12"),
        stay("now", "2020-02-01"),
        stay("year", "9999"),
    ];
    let Some(s) = installed(map, &seed).await else {
        return;
    };
    finds!(s, "Patient",
        "birthdate", "ge2020" => ["day", "month", "year"];
        "birthdate", "ge9999-12-31" => ["day", "month", "year"];
        "birthdate", "gt2020" => ["day", "month", "year"];
        "birthdate", "gt9999-12-30" => ["day", "month", "year"];
        "birthdate", "gt9999-12-31" => [];
        "birthdate", "le9999-12-31" => ["day", "month", "now", "year"];
        "birthdate", "le9999-06" => ["now", "year"];
        "birthdate", "lt9999-12-31" => ["month", "now", "year"];
        "birthdate", "lt2020" => ["now"];
        "birthdate", "9999" => ["day", "month", "year"];
        "birthdate", "9999-12" => ["day", "month"];
        "birthdate", "9999-12-31" => ["day"];
        "birthdate", "9999-12-01" => [];
        "birthdate", "ne9999-12" => ["now", "year"];
        "birthdate", "sa2020" => ["day", "month", "year"];
        "birthdate", "sa9999-06" => ["day", "month"];
        "birthdate", "sa9999" => [];
        "birthdate", "eb9999" => ["now"];
        "birthdate", "eb9999-12-31" => ["now"];
        "birthdate", "eb1990" => [];
    );
    finds!(s, "Encounter",
        "date", "ge9999-12-31" => ["day", "month", "year"];
        "date", "gt2020-06" => ["day", "month", "year"];
        "date", "gt9999-12-31" => [];
        "date", "le2020-01-01" => ["day", "month", "now", "year"];
        "date", "lt2020" => [];
        "date", "9999-12-31" => ["day", "month", "year"];
        "date", "sa2019" => ["day", "month", "now", "year"];
        "date", "eb9999-12-31" => ["now"];
    );
    s.drop_schema().await.expect("drop");
}
