//! Search semantics against a live SQL Server: what each parameter kind,
//! modifier, prefix, sort and paging option returns, and what is refused.
//!
//! One schema is installed per test and shared by many queries, because an
//! install is by far the slowest thing here. Run with `--test-threads=1`.

use std::sync::Arc;

use fhir_mssql_map::model::{RelMap, TargetKind};
use fhir_mssql_store::mssql::MsSqlStore;
use fhir_mssql_store::mssql_search::SortKey;
use fhir_mssql_store::{Audit, StoreError};
use serde_json::{Value, json};

use crate::common;

const TYPES: &[&str] = &[
    "Observation",
    "Organization",
    "Patient",
    "Practitioner",
    "RiskAssessment",
    "ValueSet",
];

fn map(schema: &str) -> RelMap {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    let mut m = RelMap::from_gz_bytes(&std::fs::read(path).expect("asset")).expect("relmap");
    m.resources.retain(|k, _| TYPES.contains(&k.as_str()));
    m.schema = schema.to_string();
    m
}

async fn install(schema: &str, resources: &[Value]) -> Option<MsSqlStore> {
    let dsn = common::dsn()?;
    let store = MsSqlStore::connect(dsn, Arc::new(map(schema)))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("search-semantics").await.expect("init");
    for r in resources {
        store.put(r, &Audit::default()).await.expect("seed");
    }
    Some(store)
}

fn pairs(q: &[(&str, &str)]) -> Vec<(String, String)> {
    q.iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// Ids matching all of `q`, in the store's default (`_id`) order.
async fn find(store: &MsSqlStore, rtype: &str, q: &[(&str, &str)]) -> Vec<String> {
    store
        .search(rtype, &pairs(q), 100, 0)
        .await
        .unwrap_or_else(|e| panic!("{rtype} {q:?}: {e}"))
}

/// Run a table of (query, expected ids) cases.
async fn expect(store: &MsSqlStore, rtype: &str, cases: &[(&str, &str, &[&str])]) {
    for (name, value, want) in cases {
        assert_eq!(
            find(store, rtype, &[(name, value)]).await,
            *want,
            "{rtype}?{name}={value}"
        );
    }
}

/// The query must be rejected as the caller's fault, naming `needle`.
async fn refused(store: &MsSqlStore, rtype: &str, name: &str, value: &str, needle: &str) {
    match store.search(rtype, &pairs(&[(name, value)]), 10, 0).await {
        Err(StoreError::Unsupported(msg)) => assert!(
            msg.contains(needle),
            "{rtype}?{name}={value}: message {msg:?} lacks {needle:?}"
        ),
        other => panic!("{rtype}?{name}={value} should be refused, got {other:?}"),
    }
}

fn key(code: &str, descending: bool) -> SortKey {
    SortKey {
        code: code.to_string(),
        descending,
    }
}

async fn sorted(store: &MsSqlStore, rtype: &str, keys: &[SortKey]) -> Vec<String> {
    store
        .search_full(rtype, &[], 100, 0, keys, false)
        .await
        .unwrap_or_else(|e| panic!("{rtype} sort {keys:?}: {e}"))
        .ids
}

fn patients() -> Vec<Value> {
    vec![
        json!({"resourceType": "Practitioner", "id": "dr1", "name": [{"family": "Who"}]}),
        json!({"resourceType": "Organization", "id": "org1", "name": "General Hospital"}),
        // Shares its id with the practitioner: only the type tells them apart.
        json!({"resourceType": "Organization", "id": "dr1", "name": "Namesake Clinic"}),
        json!({"resourceType": "Patient", "id": "p1", "active": true, "gender": "female",
               "birthDate": "1980-05-17",
               "name": [{"family": "Ámélie", "given": ["Zoë"]}],
               "identifier": [{"system": "urn:mrn", "value": "A1"}],
               "generalPractitioner": [{"reference": "Practitioner/dr1"}],
               "managingOrganization": {"reference": "Organization/org1"}}),
        json!({"resourceType": "Patient", "id": "p2", "active": false, "gender": "male",
               "birthDate": "1990-01-01",
               "name": [{"family": "Smith", "given": ["100%_sure"]}],
               "identifier": [{"value": "A1"}],
               "generalPractitioner": [{"reference": "Organization/org1"}],
               "managingOrganization": {"reference": "https://ex.org/Organization/9"}}),
        json!({"resourceType": "Patient", "id": "p3",
               "name": [{"family": "Smythe"}],
               "identifier": [{"system": "urn:other", "value": "B2"}]}),
    ]
}

#[tokio::test]
async fn string_token_reference_and_chain_queries_select_the_right_patients() {
    let Some(store) = install("fhir_mssql_sem_patient", &patients()).await else {
        return;
    };

    // Strings: default is a folded prefix, :contains a folded substring,
    // :exact the stored spelling.
    expect(
        &store,
        "Patient",
        &[
            ("family", "ame", &["p1"]),
            ("family", "AMÉ", &["p1"]),
            ("family", "sm", &["p2", "p3"]),
            ("family", "melie", &[]),
            ("family:text", "smi", &["p2"]),
            ("family:contains", "MEL", &["p1"]),
            ("family:contains", "yth", &["p3"]),
            ("family:exact", "Ámélie", &["p1"]),
            ("family:exact", "Amelie", &[]),
            ("family:exact", "smith", &[]),
            ("family", "smith,smythe", &["p2", "p3"]),
            // An empty term constrains nothing beyond having a name.
            ("family", "", &["p1", "p2", "p3"]),
            // `name` spans family and given, in different child tables.
            ("name", "zoe", &["p1"]),
            // LIKE metacharacters in a search term are literals.
            ("given:contains", "%", &["p2"]),
            ("given:contains", "_", &["p2"]),
            ("given:contains", "0%_s", &["p2"]),
            ("given:contains", "0_%s", &[]),
        ],
    )
    .await;

    expect(
        &store,
        "Patient",
        &[
            // Code-only matches any system, including none.
            ("identifier", "A1", &["p1", "p2"]),
            ("identifier", "urn:mrn|A1", &["p1"]),
            ("identifier", "|A1", &["p2"]),
            ("identifier", "urn:other|", &["p3"]),
            ("identifier", "urn:mrn|B2", &[]),
            // Token matching is case-sensitive.
            ("identifier", "a1", &[]),
            ("gender", "female", &["p1"]),
            ("gender", "female,male", &["p1", "p2"]),
            // A bare-code element has no system: only an empty one matches.
            ("gender", "|male", &["p2"]),
            ("gender", "urn:x|male", &[]),
            ("active", "true", &["p1"]),
            ("_id", "p3,p1,nope", &["p1", "p3"]),
        ],
    )
    .await;

    expect(
        &store,
        "Patient",
        &[
            ("organization", "Organization/org1", &["p1"]),
            ("organization", "org1", &["p1"]),
            ("organization:Organization", "org1", &["p1"]),
            ("organization", "https://ex.org/Organization/9", &["p2"]),
            ("organization", "Patient/org1", &[]),
            ("organization:Patient", "org1", &[]),
            // A child-table reference with several allowed types.
            ("general-practitioner", "dr1", &["p1"]),
            ("general-practitioner", "org1", &["p2"]),
            ("general-practitioner:Practitioner", "org1", &[]),
            ("general-practitioner:Organization", "org1", &["p2"]),
        ],
    )
    .await;

    // Single-hop chains, through both a base column and a child table.
    expect(
        &store,
        "Patient",
        &[
            ("organization:Organization.name", "general", &["p1"]),
            ("organization:Organization.name", "who", &[]),
            ("general-practitioner:Practitioner.family", "wh", &["p1"]),
            (
                "general-practitioner:Practitioner.family:exact",
                "Who",
                &["p1"],
            ),
            ("general-practitioner:Practitioner.family:exact", "who", &[]),
            // p2's practitioner is an Organization, so the type must match.
            ("general-practitioner:Organization.name", "general", &["p2"]),
            ("general-practitioner:Organization.name", "namesake", &[]),
            // A target type the parameter does not allow matches nothing.
            ("organization:Patient.family", "smith", &[]),
        ],
    )
    .await;

    // Separate parameters are ANDed.
    assert_eq!(
        find(&store, "Patient", &[("family", "sm"), ("gender", "male")]).await,
        ["p2"]
    );

    for (name, value, needle) in [
        ("nonsense", "x", "unsupported search parameter"),
        ("email", "x", "is not supported"),
        ("family:above", "x", "unsupported modifier :above"),
        ("gender:not", "male", "unsupported modifier :not"),
        ("birthdate:missing", "true", "unsupported modifier :missing"),
        ("organization:identifier", "x", "identifier"),
        ("_id:exact", "p1", "unsupported modifier or chain"),
        ("_lastUpdated.x", "2020", "unsupported modifier or chain"),
        ("organization.name", "x", "needs an explicit type"),
        (
            "nonsense:Organization.name",
            "x",
            "unsupported search parameter",
        ),
        (
            "organization:Medication.code",
            "x",
            "unknown chain target type",
        ),
        (
            "gender:Organization.name",
            "x",
            "is not a reference parameter",
        ),
        (
            "link:Patient.organization:Organization.name",
            "x",
            "deeper than one hop",
        ),
        (
            "organization:Organization.nonsense",
            "x",
            "unsupported search parameter",
        ),
    ] {
        refused(&store, "Patient", name, value, needle).await;
    }
    let err = store.search("Medication", &[], 10, 0).await.unwrap_err();
    assert!(
        matches!(&err, StoreError::Unsupported(m) if m.contains("unknown resource type")),
        "{err:?}"
    );

    // Sorting: absent values last in either direction.
    assert_eq!(
        sorted(&store, "Patient", &[key("birthdate", false)]).await,
        ["p1", "p2", "p3"]
    );
    assert_eq!(
        sorted(&store, "Patient", &[key("birthdate", true)]).await,
        ["p2", "p1", "p3"]
    );
    assert_eq!(
        sorted(&store, "Patient", &[key("_id", true)]).await,
        ["p3", "p2", "p1"]
    );
    assert_eq!(
        sorted(&store, "Patient", &[key("gender", true)]).await,
        ["p2", "p1", "p3"]
    );
    // A reference sorts by its target id: "org1" is the only non-null one.
    assert_eq!(
        sorted(&store, "Patient", &[key("organization", false)]).await[0],
        "p1"
    );
    // Insert order was p1, p2, p3.
    assert_eq!(
        sorted(&store, "Patient", &[key("_lastUpdated", true)]).await,
        ["p3", "p2", "p1"]
    );
    for (code, needle) in [
        ("family", "not a base-table parameter"),
        ("nonsense", "unsupported sort parameter"),
    ] {
        let err = store
            .search_full("Patient", &[], 10, 0, &[key(code, false)], false)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, StoreError::Unsupported(m) if m.contains(needle)),
            "sort {code}: {err:?}"
        );
    }

    // Keyset paging narrows the page, never the total.
    let page = store
        .search_page("Patient", &[], 1, 0, &[], true, Some("p1"))
        .await
        .expect("cursor");
    assert_eq!(page.ids, ["p2"]);
    assert_eq!(page.total, Some(3));
    let page = store
        .search_page(
            "Patient",
            &pairs(&[("family", "sm")]),
            10,
            0,
            &[],
            true,
            Some("p2"),
        )
        .await
        .expect("filtered cursor");
    assert_eq!(page.ids, ["p3"]);
    assert_eq!(page.total, Some(2));

    // _count=0 returns no rows but still counts.
    for q in [vec![], pairs(&[("family", "sm")])] {
        let page = store
            .search_full("Patient", &q, 0, 0, &[], true)
            .await
            .expect("count only");
        assert!(page.ids.is_empty(), "{:?}", page.ids);
        assert_eq!(page.total, Some(if q.is_empty() { 3 } else { 2 }));
    }
    let page = store
        .search_full("Patient", &[], 10, 0, &[], false)
        .await
        .expect("no total");
    assert_eq!(page.total, None);

    // A map generated before folding existed has no `_norm` companion; the
    // same installed schema is still searchable through the stored column.
    let mut legacy = map("fhir_mssql_sem_patient");
    for def in &mut legacy.resources.get_mut("Patient").expect("Patient").search {
        for target in &mut def.targets {
            if let TargetKind::Str { norm, .. } = &mut target.kind {
                *norm = None;
            }
        }
    }
    let old = MsSqlStore::connect(common::dsn().expect("dsn"), Arc::new(legacy))
        .await
        .expect("connect legacy");
    expect(
        &old,
        "Patient",
        &[
            ("family", "Sm", &["p2", "p3"]),
            ("family:text", "Smi", &["p2"]),
            ("family", "mith", &[]),
            ("family:contains", "myth", &["p3"]),
            ("family:exact", "Smith", &["p2"]),
            ("given:contains", "%", &["p2"]),
        ],
    )
    .await;
    refused(
        &old,
        "Patient",
        "family:above",
        "x",
        "unsupported modifier :above",
    )
    .await;

    store.drop_schema().await.expect("drop");
}

fn observation(id: &str, extra: Value) -> Value {
    let mut base = json!({"resourceType": "Observation", "id": id, "status": "final",
                          "code": {"text": "x"}});
    for (k, v) in extra.as_object().expect("object") {
        base[k.as_str()] = v.clone();
    }
    base
}

fn quantity(value: f64, code: &str) -> Value {
    json!({"value": value, "system": "http://unitsofmeasure.org", "code": code})
}

fn clinical() -> Vec<Value> {
    let mut out = patients();
    out.extend([
        observation(
            "o1",
            json!({"subject": {"reference": "Patient/p1"},
                   "effectiveDateTime": "2020-03-01T10:00:00Z",
                   "valueQuantity": quantity(5.0, "mg")}),
        ),
        observation(
            "o2",
            json!({"subject": {"reference": "Patient/p2"},
                   "effectivePeriod": {"start": "2021-01-01", "end": "2021-01-31"},
                   "valueQuantity": quantity(5.04, "g")}),
        ),
        observation(
            "o3",
            json!({"status": "amended",
                   "subject": {"reference": "Group/p1"},
                   "effectivePeriod": {"start": "2022-06-01"},
                   "valueQuantity": quantity(10.0, "mg")}),
        ),
        json!({"resourceType": "RiskAssessment", "id": "r1", "status": "final",
               "subject": {"reference": "Patient/p1"},
               "prediction": [{"probabilityDecimal": 0.2}]}),
        json!({"resourceType": "RiskAssessment", "id": "r2", "status": "final",
               "subject": {"reference": "Patient/p2"},
               "prediction": [{"probabilityDecimal": 0.85}]}),
        json!({"resourceType": "ValueSet", "id": "v1", "status": "active",
               "url": "http://ex.org/vs/b"}),
        json!({"resourceType": "ValueSet", "id": "v2", "status": "active",
               "url": "http://ex.org/vs/a"}),
    ]);
    out
}

#[tokio::test]
async fn date_number_quantity_and_uri_queries_honour_their_prefixes() {
    let Some(store) = install("fhir_mssql_sem_clinical", &clinical()).await else {
        return;
    };

    // A date-only column: every prefix, with the boundary day inside the year.
    expect(
        &store,
        "Patient",
        &[
            ("birthdate", "1980", &["p1"]),
            ("birthdate", "eq1980-05-17", &["p1"]),
            ("birthdate", "1980-05-18", &[]),
            ("birthdate", "ne1980", &["p2"]),
            ("birthdate", "lt1980-05-17", &[]),
            ("birthdate", "le1980-05-17", &["p1"]),
            ("birthdate", "gt1980-05-17", &["p2"]),
            ("birthdate", "ge1980-05-17", &["p1", "p2"]),
            ("birthdate", "sa1980", &["p2"]),
            ("birthdate", "eb1990", &["p1"]),
            ("birthdate", "1980,1990", &["p1", "p2"]),
        ],
    )
    .await;

    // Dates that are a dateTime on one resource and a Period on another.
    // (`gt`/`ge` are covered by the ignored defect test below.)
    expect(
        &store,
        "Observation",
        &[
            ("date", "2020", &["o1"]),
            ("date", "2021", &["o2"]),
            ("date", "ne2021", &["o1", "o3"]),
            ("date", "lt2021", &["o1"]),
            ("date", "le2020", &["o1"]),
            ("date", "sa2020", &["o2", "o3"]),
            // The open-ended period in o3 never ends before anything.
            ("date", "eb2022", &["o1", "o2"]),
            // o2 starts before this day but ends after it.
            ("date", "eb2021-01-15", &["o1"]),
        ],
    )
    .await;

    // An open-ended period reaches into any later range. Only membership is
    // asserted: the full result set is the subject of that defect test.
    for q in ["gt2030", "ge2030"] {
        let ids = find(&store, "Observation", &[("date", q)]).await;
        assert!(ids.contains(&"o3".to_string()), "date={q}: {ids:?}");
    }

    // Resources were all written during this test run.
    expect(
        &store,
        "Observation",
        &[
            ("_lastUpdated", "gt2000", &["o1", "o2", "o3"]),
            ("_lastUpdated", "lt2000", &[]),
            ("_lastUpdated", "lt2000,gt2000", &["o1", "o2", "o3"]),
        ],
    )
    .await;

    // Quantities compare numerically with the written precision, and the
    // system and code parts each narrow further.
    expect(
        &store,
        "Observation",
        &[
            ("value-quantity", "5.0", &["o1", "o2"]),
            ("value-quantity", "5.00", &["o1"]),
            ("value-quantity", "ne5.0", &["o3"]),
            ("value-quantity", "gt9", &["o3"]),
            ("value-quantity", "ge10", &["o3"]),
            ("value-quantity", "le5", &["o1"]),
            (
                "value-quantity",
                "5.0|http://unitsofmeasure.org|mg",
                &["o1"],
            ),
            ("value-quantity", "5.0||g", &["o2"]),
            (
                "value-quantity",
                "5.0|http://unitsofmeasure.org",
                &["o1", "o2"],
            ),
            ("value-quantity", "5.0|http://other|mg", &[]),
        ],
    )
    .await;

    // Reference type restriction: Group/p1 is not Patient/p1.
    expect(
        &store,
        "Observation",
        &[
            ("subject", "Patient/p1", &["o1"]),
            ("subject", "p1", &["o1", "o3"]),
            ("patient", "p1", &["o1"]),
            ("patient", "Group/p1", &[]),
            ("subject:Group", "p1", &["o3"]),
            ("subject:Patient", "Group/p1", &[]),
            ("subject:Patient.family", "smith", &["o2"]),
            ("subject:Patient.birthdate", "lt1985", &["o1"]),
            ("status", "amended", &["o3"]),
        ],
    )
    .await;

    expect(
        &store,
        "RiskAssessment",
        &[
            ("probability", "0.85", &["r2"]),
            ("probability", "ne0.2", &["r2"]),
            ("probability", "gt0.5", &["r2"]),
            ("probability", "lt0.5", &["r1"]),
            ("probability", "ge0.2", &["r1", "r2"]),
            ("probability", "le0.2", &["r1"]),
        ],
    )
    .await;

    expect(
        &store,
        "ValueSet",
        &[
            ("url", "http://ex.org/vs/a", &["v2"]),
            ("url", "HTTP://EX.ORG/VS/A", &[]),
            ("url", "http://ex.org/vs", &[]),
        ],
    )
    .await;
    assert_eq!(
        sorted(&store, "ValueSet", &[key("url", false)]).await,
        ["v2", "v1"]
    );
    assert_eq!(
        sorted(&store, "Observation", &[key("date", true)]).await[0],
        "o1"
    );

    for (rtype, name, value, needle) in [
        ("Patient", "birthdate", "yesterday", "invalid date value"),
        ("Patient", "birthdate", "ap1980", "unsupported date prefix"),
        ("Observation", "_lastUpdated", "soon", "invalid date value"),
        (
            "Observation",
            "value-quantity",
            "gtten",
            "invalid number value",
        ),
        (
            "RiskAssessment",
            "probability",
            "high",
            "invalid number value",
        ),
        ("Observation", "code-value-quantity", "x", "composite"),
        (
            "ValueSet",
            "url:below",
            "http://ex.org",
            "unsupported modifier :below",
        ),
    ] {
        refused(&store, rtype, name, value, needle).await;
    }

    store.drop_schema().await.expect("drop");
}

/// Defect: `mssql_search.rs` `date_pred`, `gt`/`ge` arms with an end column.
/// `COALESCE(end, '9999-…') >= bound` is also true when the resource has no
/// Period at all (start and end both NULL), so every resource without an
/// `effectivePeriod` matches `date=gt…`, whatever its date.
#[tokio::test]
#[ignore = "defect: date=gt/ge on a Period-capable parameter matches rows with no Period"]
async fn defect_date_gt_matches_resources_without_a_period() {
    let Some(store) = install(
        "fhir_mssql_defect_gt",
        &[
            observation("old", json!({"effectiveDateTime": "1999-01-01"})),
            observation("undated", json!({})),
        ],
    )
    .await
    else {
        return;
    };
    let gt = find(&store, "Observation", &[("date", "gt2020")]).await;
    let ge = find(&store, "Observation", &[("date", "ge2020")]).await;
    store.drop_schema().await.expect("drop");
    assert_eq!((gt, ge), (Vec::<String>::new(), Vec::<String>::new()));
}

/// Defect: `mssql_search.rs` `date_pred`, `lt`/`le` arms compare the start
/// column only, so a Period with no start (open towards the past) never
/// matches.
#[tokio::test]
#[ignore = "defect: date=lt/le misses a Period that has an end but no start"]
async fn defect_date_lt_misses_a_period_with_no_start() {
    let Some(store) = install(
        "fhir_mssql_defect_lt",
        &[observation(
            "open-start",
            json!({"effectivePeriod": {"end": "2019-01-01"}}),
        )],
    )
    .await
    else {
        return;
    };
    let lt = find(&store, "Observation", &[("date", "lt2020")]).await;
    let le = find(&store, "Observation", &[("date", "le2020")]).await;
    store.drop_schema().await.expect("drop");
    assert_eq!(
        (lt, le),
        (vec!["open-start".into()], vec!["open-start".into()])
    );
}

/// Defect: `mssql_search.rs` `sort_col` orders a quantity or number by its
/// lexical text column without the `CAST(… AS FLOAT)` that filtering uses.
#[tokio::test]
#[ignore = "defect: _sort on a quantity orders lexicographically (10 before 9)"]
async fn defect_sort_by_quantity_is_lexicographic() {
    let Some(store) = install(
        "fhir_mssql_defect_sort",
        &[
            observation("nine", json!({"valueQuantity": {"value": 9}})),
            observation("ten", json!({"valueQuantity": {"value": 10}})),
        ],
    )
    .await
    else {
        return;
    };
    let ids = sorted(&store, "Observation", &[key("value-quantity", false)]).await;
    store.drop_schema().await.expect("drop");
    assert_eq!(ids, ["nine", "ten"]);
}

/// Defect: T-SQL `LIKE` treats `[…]` as a character class, and the shared
/// `like_escape` used by `target_pred` does not escape `[`.
#[tokio::test]
#[ignore = "defect: '[' in a string search term is a LIKE wildcard on SQL Server"]
async fn defect_bracket_in_contains_is_a_wildcard() {
    let Some(store) = install(
        "fhir_mssql_defect_like",
        &[
            json!({"resourceType": "Patient", "id": "literal", "name": [{"family": "a[bc]d"}]}),
            json!({"resourceType": "Patient", "id": "other", "name": [{"family": "abd"}]}),
        ],
    )
    .await
    else {
        return;
    };
    let ids = find(&store, "Patient", &[("family:contains", "[bc]")]).await;
    store.drop_schema().await.expect("drop");
    assert_eq!(ids, ["literal"]);
}
