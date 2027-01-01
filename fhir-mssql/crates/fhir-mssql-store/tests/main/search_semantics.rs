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
    "Invoice",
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

    // An open-ended period reaches into any later range.
    expect(
        &store,
        "Observation",
        &[("date", "gt2030", &["o3"]), ("date", "ge2030", &["o3"])],
    )
    .await;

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
            ("url:below", "http://ex.org/vs", &["v1", "v2"]),
            ("url:below", "http://ex.org/vs/", &["v1", "v2"]),
            ("url:below", "http://ex.org/vs/a", &["v2"]),
            ("url:below", "http://ex.org/v", &[]),
            ("url:below", "HTTP://EX.ORG/VS", &[]),
        ],
    )
    .await;
    assert_eq!(
        sorted(&store, "ValueSet", &[key("url", false)]).await,
        ["v2", "v1"]
    );
    // `date` searches more than one element, so it is no sort key (P6.3d).
    let by_date = store
        .search_full("Observation", &[], 100, 0, &[key("date", true)], false)
        .await;
    assert!(
        matches!(&by_date, Err(StoreError::Unsupported(m)) if m.contains("more than one element")),
        "{by_date:?}"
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
            "url:above",
            "http://ex.org",
            "unsupported modifier :above",
        ),
        (
            "ValueSet",
            "url:below",
            "",
            ":below requires a non-empty URI",
        ),
    ] {
        refused(&store, rtype, name, value, needle).await;
    }

    store.drop_schema().await.expect("drop");
}

/// `date=gt/ge` must not match a resource that has no date or Period at all.
#[tokio::test]
async fn regression_date_gt_matches_resources_without_a_period() {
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

/// A Period with no start is open towards the past.
#[tokio::test]
async fn regression_date_lt_misses_a_period_with_no_start() {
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

/// `_sort` on a quantity orders numerically, not lexically.
#[tokio::test]
async fn regression_sort_by_quantity_is_lexicographic() {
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

/// `[` is a literal in a string search term, not a T-SQL `LIKE` class.
#[tokio::test]
async fn regression_bracket_in_contains_is_a_wildcard() {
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

/// `[` in the default prefix search and on a map without folded columns.
#[tokio::test]
async fn regression_bracket_is_literal_on_a_map_without_folded_columns() {
    let Some(store) = install(
        "fhir_mssql_defect_like_legacy",
        &[
            json!({"resourceType": "Patient", "id": "literal", "name": [{"family": "[bc]d"}]}),
            json!({"resourceType": "Patient", "id": "other", "name": [{"family": "bd"}]}),
        ],
    )
    .await
    else {
        return;
    };
    expect(&store, "Patient", &[("family", "[bc]", &["literal"])]).await;
    let mut legacy = map("fhir_mssql_defect_like_legacy");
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
            ("family", "[bc]", &["literal"]),
            ("family:contains", "[bc]", &["literal"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// Every prefix against absent values and Periods open at either end.
#[tokio::test]
async fn regression_period_prefixes_with_open_and_absent_values() {
    let Some(store) = install(
        "fhir_mssql_defect_period",
        &[
            observation(
                "closed",
                json!({"effectivePeriod": {"start": "2018-03-01", "end": "2018-03-31"}}),
            ),
            observation("empty", json!({})),
            observation("noend", json!({"effectivePeriod": {"start": "2022-06-01"}})),
            observation("nostart", json!({"effectivePeriod": {"end": "2016-01-01"}})),
        ],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("date", "eq2015", &["nostart"]),
            ("date", "eq2018", &["closed"]),
            ("date", "eq2023", &["noend"]),
            ("date", "ne2015", &["closed", "noend"]),
            ("date", "ne2018", &["noend", "nostart"]),
            ("date", "lt2018", &["nostart"]),
            ("date", "le2018", &["closed", "nostart"]),
            ("date", "gt2018", &["noend"]),
            ("date", "ge2018", &["closed", "noend"]),
            ("date", "sa2018", &["noend"]),
            ("date", "eb2018", &["nostart"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// A partial-precision `Period.end` covers the whole of that precision.
#[tokio::test]
async fn regression_partial_period_end_covers_its_precision() {
    let Some(store) = install(
        "fhir_mssql_defect_partend",
        &[
            observation(
                "day",
                json!({"effectivePeriod": {"start": "2018-01-01", "end": "2018-02-15"}}),
            ),
            observation(
                "last",
                json!({"effectivePeriod": {"start": "9999", "end": "9999"}}),
            ),
            observation(
                "month",
                json!({"effectivePeriod": {"start": "2018-01", "end": "2018-02"}}),
            ),
            observation(
                "year",
                json!({"effectivePeriod": {"start": "2017", "end": "2018"}}),
            ),
        ],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("date", "2018-02-15", &["day", "month", "year"]),
            ("date", "ge2018-02-15", &["day", "last", "month", "year"]),
            ("date", "gt2018-02-15", &["last", "month", "year"]),
            ("date", "gt2018-02", &["last", "year"]),
            ("date", "ge2018-03-01", &["last", "year"]),
            ("date", "ge2019", &["last"]),
            ("date", "eb2018-02-28", &["day"]),
            ("date", "eb2018-03-01", &["day", "month"]),
            ("date", "eb2019", &["day", "month", "year"]),
            ("date", "ne2018-02-20", &["day", "last"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// FHIR `\,` is a literal comma, in every parameter kind.
#[tokio::test]
async fn regression_escaped_comma_is_part_of_the_value() {
    let Some(store) = install(
        "fhir_mssql_defect_comma",
        &[
            json!({"resourceType": "Patient", "id": "jr", "name": [{"family": "Smith, Jr"}],
                   "identifier": [{"system": "urn:x", "value": "a,b"}],
                   "managingOrganization": {"reference": "https://ex.org/o?ids=1,2"}}),
            json!({"resourceType": "Patient", "id": "plain", "name": [{"family": "Smith"}],
                   "identifier": [{"system": "urn:x", "value": "a"}]}),
            json!({"resourceType": "ValueSet", "id": "v", "status": "active",
                   "url": "http://ex.org/a,b"}),
        ],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Patient",
        &[
            ("family:exact", r"Smith\, Jr", &["jr"]),
            ("family", r"smith\, j", &["jr"]),
            ("family:contains", r"th\, J", &["jr"]),
            ("identifier", r"a\,b", &["jr"]),
            ("identifier", r"urn:x|a\,b", &["jr"]),
            ("organization", r"https://ex.org/o?ids=1\,2", &["jr"]),
            ("organization:Organization.name", r"a\,b", &[]),
            ("_id", r"plain\,jr", &[]),
        ],
    )
    .await;
    expect(
        &store,
        "ValueSet",
        &[("url", r"http://ex.org/a\,b", &["v"])],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// Ids, tokens, `:exact` and uris are case- and accent-sensitive (the columns
/// carry a `BIN2` collation); default string search is not.
#[tokio::test]
async fn equality_lookups_are_binary() {
    let Some(store) = install(
        "fhir_mssql_sem_binary",
        &[
            observation("upper", json!({"subject": {"reference": "Patient/A"}})),
            observation("lower", json!({"subject": {"reference": "Patient/a"}})),
            json!({"resourceType": "Patient", "id": "a", "name": [{"family": "Ámy"}],
                   "identifier": [{"system": "urn:x", "value": "k"}]}),
            json!({"resourceType": "Patient", "id": "A", "name": [{"family": "amy"}],
                   "identifier": [{"system": "urn:X", "value": "K"}]}),
        ],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("subject", "Patient/A", &["upper"]),
            ("subject", "a", &["lower"]),
            ("subject:Patient.identifier", "k", &["lower"]),
        ],
    )
    .await;
    expect(
        &store,
        "Patient",
        &[
            ("_id", "a", &["a"]),
            ("identifier", "k", &["a"]),
            ("identifier", "urn:X|K", &["A"]),
            ("family:exact", "Amy", &[]),
            ("family", "amy", &["A", "a"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_money_search_honours_its_system_and_code() {
    let Some(store) = install(
        "money",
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
        let got = find(&store, "Invoice", &[("totalgross", query)]).await;
        assert_eq!(got, want, "totalgross={query}");
    }
}

/// SQL Server takes at most 2,098 bound values in one statement (M14.42). A
/// search needing more is the caller's to narrow, and says so, rather than
/// surfacing as a database fault.
#[tokio::test]
async fn a_search_over_the_parameter_limit_is_refused() {
    let Some(store) = install("binds", &[json!({"resourceType": "Patient", "id": "a"})]).await
    else {
        return;
    };
    let ids = |n: usize| pairs(&[("_id", &vec!["a"; n].join(","))]);

    let most = store
        .search_page("Patient", &ids(2098), 10, 0, &[], true, None)
        .await
        .expect("2098 values");
    assert_eq!(most.ids, ["a"]);
    // The keyset cursor is a bound value too.
    for (params, cursor) in [(ids(2099), None), (ids(2098), Some(""))] {
        match store
            .search_page("Patient", &params, 10, 0, &[], true, cursor)
            .await
        {
            Err(StoreError::Unsupported(msg)) => {
                assert!(msg.contains("2098"), "{msg}");
                assert!(!msg.contains("SELECT"), "{msg}");
            }
            other => panic!("should be refused, got {other:?}"),
        }
    }
    store.drop_schema().await.expect("drop");
}

/// P6.2c: matching is exact. SQL Server's `=` pads the shorter side, so `A1`
/// matched `A1 ` whatever the column's collation.
#[tokio::test]
async fn a_trailing_space_distinguishes_values() {
    let patient = |id: &str, value: &str, family: &str| {
        json!({"resourceType": "Patient", "id": id, "active": true,
               "identifier": [{"system": "http://s", "value": value}],
               "name": [{"family": family}],
               "managingOrganization": {"reference": "Organization/o"}})
    };
    let Some(store) = install(
        "trailing_space",
        &[patient("bare", "A1", "Li"), patient("padded", "A1 ", "Li ")],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Patient",
        &[
            ("identifier", "A1", &["bare"]),
            ("identifier", "A1 ", &["padded"]),
            ("identifier", "http://s|A1", &["bare"]),
            ("identifier", "http://s |A1", &[]),
            ("family:exact", "Li", &["bare"]),
            ("family:exact", "Li ", &["padded"]),
            // A prefix match: only the padded name starts with "li ".
            ("family", "Li ", &["padded"]),
            ("family", "Li", &["bare", "padded"]),
            ("_id", "bare ", &[]),
            ("organization", "Organization/o", &["bare", "padded"]),
            ("organization", "Organization/o ", &[]),
            // A BIT column, which a length comparison must not touch.
            ("active", "true", &["bare", "padded"]),
        ],
    )
    .await;
}

/// M14.43: SQL Server compares keys with padding, so `p1 ` named the resource
/// `p1`: writing it replaced `p1` and deleting it deleted `p1`.
#[tokio::test]
async fn an_id_ending_in_a_space_names_nothing() {
    let patient = json!({"resourceType": "Patient", "id": "p1", "active": true});
    let Some(store) = install("padded_id", std::slice::from_ref(&patient)).await else {
        return;
    };
    let audit = Audit::default();
    let padded = json!({"resourceType": "Patient", "id": "p1 ", "active": false});
    // A space is outside the FHIR® id production, so since db:R4.6 the
    // shredder refuses the write before M14.43's own check is reached.
    assert!(matches!(
        store.put(&padded, &audit).await,
        Err(StoreError::Shred(_))
    ));
    assert!(matches!(
        store.purge("Patient", "p1 ", &audit).await,
        Err(StoreError::Unsupported(_))
    ));
    assert_eq!(store.get("Patient", "p1 ").await.expect("get"), None);
    // SQL Server compares "p1 " equal to "p1": neither may answer for the other.
    let delete = fhir_mssql_store::TxOp::Delete {
        rtype: "Patient".into(),
        id: "p1 ".into(),
    };
    let done = store.transact(&[delete]).await.expect("transaction");
    assert!(matches!(
        done[..],
        [fhir_mssql_store::TxOutcome::Delete(false)]
    ));
    for (id, want) in [
        ("p1 ", fhir_mssql_store::ResourceStatus::Unknown),
        ("p1", fhir_mssql_store::ResourceStatus::Active(1)),
    ] {
        assert_eq!(store.status("Patient", id).await.expect("status"), want);
    }
    assert!(
        store
            .history("Patient", "p1 ")
            .await
            .expect("history")
            .is_empty()
    );
    assert!(
        store
            .vread("Patient", "p1 ", 1)
            .await
            .expect("vread")
            .is_none()
    );
    assert_eq!(
        store
            .delete("Patient", "p1 ", &audit)
            .await
            .expect("delete"),
        None
    );
    // `p1` is as it was written, with its one version.
    assert_eq!(
        store.get("Patient", "p1").await.expect("get"),
        Some(patient)
    );
    assert_eq!(
        store.history("Patient", "p1").await.expect("history").len(),
        1
    );
}

/// F-119: a point value with year, month or day precision covers that whole
/// span. `eq` means contained in the searched range; `gt`, `ge` and `eb`
/// use the end of the stored span.
#[tokio::test]
async fn partial_precision_point_dates_cover_their_span() {
    let at = |id: &str, d: &str| json!({"resourceType": "Patient", "id": id, "birthDate": d, "deceasedDateTime": d});
    let Some(store) = install(
        "fhir_mssql_sem_partial_point",
        &[
            at("y", "2018"),
            at("m", "2018-06"),
            at("d", "2018-06-15"),
            at("n", "2019-01-01"),
        ],
    )
    .await
    else {
        return;
    };
    // The same answers from a `date` column and from a `datetime2` one.
    for name in ["birthdate", "death-date"] {
        expect(
            &store,
            "Patient",
            &[
                (name, "2018", &["d", "m", "y"]),
                (name, "2018-06", &["d", "m"]),
                (name, "2018-06-15", &["d"]),
                (name, "2018-01-01", &[]),
                (name, "ne2018-06", &["n", "y"]),
                (name, "gt2018-06", &["n", "y"]),
                (name, "gt2018-05", &["d", "m", "n", "y"]),
                (name, "ge2018-07", &["n", "y"]),
                (name, "eb2019", &["d", "m", "y"]),
                (name, "eb2018-07", &["d", "m"]),
                (name, "lt2018-06", &["y"]),
                (name, "sa2018-06", &["n"]),
            ],
        )
        .await;
    }
    // A search value with a time is narrower than a stored day: the day is
    // not inside it, and starts before it (audit of 2026-12-07, finding 2).
    for name in ["birthdate", "death-date"] {
        expect(
            &store,
            "Patient",
            &[
                (name, "2018-06-15T12:00:00Z", &[]),
                (name, "ne2018-06-15T12:00:00Z", &["d", "m", "n", "y"]),
                (name, "lt2018-06-15T12:00:00Z", &["d", "m", "y"]),
                (name, "le2018-06-15T12:00:00Z", &["d", "m", "y"]),
                (name, "gt2018-06-15T12:00:00Z", &["d", "m", "n", "y"]),
                (name, "ge2018-06-15T12:00:00Z", &["d", "m", "n", "y"]),
                (name, "sa2018-06-15T12:00:00Z", &["n"]),
                (name, "eb2018-06-15T12:00:00Z", &[]),
                (name, "lt2018-06-15T00:00:00Z", &["m", "y"]),
                (name, "ge2018-06-16T00:00:00Z", &["m", "n", "y"]),
                (name, "2018-06-16T00:30:00+02:00", &[]),
                (name, "lt2018-06-16T00:30:00+02:00", &["d", "m", "y"]),
                (name, "gt2018-06-16T00:30:00+02:00", &["d", "m", "n", "y"]),
            ],
        )
        .await;
    }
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
    let Some(store) = install("fhir_mssql_sem_l15a", &docs).await else {
        return;
    };

    expect(
        &store,
        "Patient",
        &[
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
        ],
    )
    .await;
    for (id, expected_family) in cases_seed {
        let got = store
            .get("Patient", id)
            .await
            .expect("get")
            .expect("present");
        let got_family = got["name"][0]["family"]
            .as_str()
            .expect("reconstructed family string");
        assert_eq!(
            got_family.chars().collect::<Vec<_>>(),
            expected_family.chars().collect::<Vec<_>>(),
            "codepoint-exact reconstruction for {id}"
        );
    }
    store.drop_schema().await.expect("drop");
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
    let Some(store) = install("fhir_mssql_sem_p62g", &docs).await else {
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
        let mut found = find(&store, rtype, &[(param, query)]).await;
        found.sort();
        assert_eq!(found, want, "{rtype}?{param}={query}");
    }
    store.drop_schema().await.expect("drop");
}

/// `U6` / `U7` / `U8`: digest (`_h`) and bounded (`_idx`) adjunct collisions on
/// SQL Server must be rejected by confirming against the source `NVARCHAR(MAX)`
/// column (`exact` / binary-collation `LIKE`).
#[tokio::test]
async fn digest_and_bounded_adjunct_collisions_are_rejected_by_source_confirmation() {
    let shared_prefix = format!("http://example.org/{}", "a".repeat(440));
    let long_v1 = format!("{shared_prefix}/v1/leaf");
    let long_v2 = format!("{shared_prefix}/v2/leaf");
    let long_prefix_v1 = format!("{shared_prefix}/v1");

    let docs = [
        json!({
            "resourceType": "Patient",
            "id": "ann",
            "identifier": [{"system": "urn:s", "value": "id-ann"}],
            "name": [{"family": "Ærø"}]
        }),
        json!({
            "resourceType": "Patient",
            "id": "bob",
            "identifier": [{"system": "urn:s", "value": "id-bob"}],
            "name": [{"family": "Brown"}]
        }),
        json!({
            "resourceType": "ValueSet",
            "id": "root",
            "status": "active",
            "url": "http://example.org/ValueSet"
        }),
        json!({
            "resourceType": "ValueSet",
            "id": "child",
            "status": "active",
            "url": "http://example.org/ValueSet/child"
        }),
        json!({
            "resourceType": "ValueSet",
            "id": "sibling",
            "status": "active",
            "url": "http://example.org/ValueSet2"
        }),
        json!({
            "resourceType": "ValueSet",
            "id": "case-trap",
            "status": "active",
            "url": "http://example.org/valueset/child"
        }),
        json!({
            "resourceType": "ValueSet",
            "id": "long-1",
            "status": "active",
            "url": long_v1
        }),
        json!({
            "resourceType": "ValueSet",
            "id": "long-2",
            "status": "active",
            "url": long_v2
        }),
    ];
    let Some(store) = install("fhir_mssql_adjunct_u8", &docs).await else {
        return;
    };

    // Simulate digest hash collisions on `family_h` / `value_h` / `system_h`,
    // and tamper `sibling.url_idx` to match `child.url_idx`.
    store
        .exec_raw(
            "UPDATE [fhir_mssql_adjunct_u8].[patient_name] \
             SET [family_h] = (SELECT [family_h] FROM [fhir_mssql_adjunct_u8].[patient_name] WHERE [rid] = 'ann') \
             WHERE [rid] = 'bob'",
        )
        .await
        .expect("collide family_h");
    store
        .exec_raw(
            "UPDATE [fhir_mssql_adjunct_u8].[patient_identifier] \
             SET [value_h] = (SELECT [value_h] FROM [fhir_mssql_adjunct_u8].[patient_identifier] WHERE [rid] = 'ann'), \
                 [system_h] = (SELECT [system_h] FROM [fhir_mssql_adjunct_u8].[patient_identifier] WHERE [rid] = 'ann') \
             WHERE [rid] = 'bob'",
        )
        .await
        .expect("collide identifier digests");
    store
        .exec_raw(
            "UPDATE [fhir_mssql_adjunct_u8].[value_set] \
             SET [url_idx] = (SELECT [url_idx] FROM [fhir_mssql_adjunct_u8].[value_set] WHERE [id] = 'child') \
             WHERE [id] = 'sibling'",
        )
        .await
        .expect("tamper url_idx");

    assert_eq!(
        find(&store, "Patient", &[("family:exact", "Ærø")]).await,
        ["ann"]
    );
    assert_eq!(
        find(&store, "Patient", &[("identifier", "urn:s|id-ann")]).await,
        ["ann"]
    );
    let mut below_hits = find(
        &store,
        "ValueSet",
        &[("url:below", "http://example.org/ValueSet")],
    )
    .await;
    below_hits.sort();
    assert_eq!(below_hits, ["child", "root"]);
    assert_eq!(
        find(&store, "ValueSet", &[("url:below", &long_prefix_v1)]).await,
        ["long-1"]
    );

    store.drop_schema().await.expect("drop");
}

/// M14.8a: a stored number `FLOAT` cannot hold matches no search and sorts last,
/// and does not stop the others from being found.
#[tokio::test]
async fn a_stored_number_out_of_range_does_not_break_the_search() {
    let observation = |id: &str, value: &str| -> Value {
        serde_json::from_str(&format!(
            r#"{{"resourceType": "Observation", "id": "{id}", "status": "final",
                "code": {{"text": "x"}},
                "valueQuantity": {{"value": {value}, "code": "mg"}}}}"#
        ))
        .expect("json")
    };
    let Some(store) = install(
        "fhir_mssql_sem_range",
        &[
            observation("huge", "1e400"),
            observation("minus-huge", "-1e400"),
            observation("nine", "9"),
            observation("ten", "10"),
            observation("tiny", "1e-400"),
        ],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("value-quantity", "gt5", &["nine", "ten"]),
            ("value-quantity", "10||mg", &["ten"]),
            ("value-quantity", "lt10", &["nine", "tiny"]),
            ("value-quantity", "ne10", &["nine", "tiny"]),
            ("value-quantity", "gt1e-400", &["nine", "ten"]),
        ],
    )
    .await;
    refused(&store, "Observation", "value-quantity", "gt1e400", "number").await;
    for id in ["huge", "minus-huge", "tiny"] {
        assert!(store.get("Observation", id).await.expect("get").is_some());
    }
    assert_eq!(
        sorted(&store, "Observation", &[key("value-quantity", true)]).await,
        ["ten", "nine", "tiny", "huge", "minus-huge"]
    );
    store.drop_schema().await.expect("drop");
}

/// M14.16a: `NVARCHAR(450)` holds 450 UTF-16 units, so a character outside the
/// Basic Multilingual Plane counts twice when a key is written and searched.
#[tokio::test]
async fn long_values_outside_the_basic_plane_are_stored_and_found() {
    let ji = |n: usize| "𠮷".repeat(n);
    let patient = |id: &str, family: String| json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]});
    let long_url = format!("http://e/{}", ji(300));
    let Some(store) = install(
        "fhir_mssql_sem_units",
        &[
            patient("even", ji(300)),
            // The 450th unit falls inside a character.
            patient("odd", format!("a{}", ji(300))),
            json!({"resourceType": "ValueSet", "id": "v", "status": "active", "url": long_url}),
            json!({"resourceType": "ValueSet", "id": "w", "status": "active",
                   "url": format!("{long_url}/w")}),
        ],
    )
    .await
    else {
        return;
    };
    let (even, odd) = (ji(225), format!("a{}", ji(224)));
    let whole = ji(300);
    expect(
        &store,
        "Patient",
        &[
            ("family", "𠮷", &["even"]),
            ("family", &even, &["even"]),
            ("family", &odd, &["odd"]),
            ("family:exact", &whole, &["even"]),
        ],
    )
    .await;
    // Longer than the column: refused, not answered from the part that fits.
    for name in ["family", "family:contains"] {
        refused(&store, "Patient", name, &ji(226), ":exact").await;
    }
    expect(
        &store,
        "ValueSet",
        &[
            ("url", &long_url, &["v"]),
            ("url:below", &long_url, &["v", "w"]),
            ("url:below", "http://e/", &["v", "w"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// A boolean token is `true` or `false`; any other text matches nothing.
#[tokio::test]
async fn a_token_that_is_not_a_boolean_matches_no_boolean() {
    let Some(store) = install("fhir_mssql_sem_bool", &patients()).await else {
        return;
    };
    expect(
        &store,
        "Patient",
        &[
            ("active", "true", &["p1"]),
            ("active", "false", &["p2"]),
            ("active", "|true", &["p1"]),
            ("active", "maybe", &[]),
            ("active", "1", &[]),
            ("active", "", &[]),
            ("active", "maybe,false", &["p2"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}

/// A sort key given twice sorts as it does once.
#[tokio::test]
async fn a_repeated_sort_key_is_harmless() {
    let Some(store) = install("fhir_mssql_sem_sort_twice", &patients()).await else {
        return;
    };
    for (keys, want) in [
        (
            vec![key("birthdate", true), key("birthdate", false)],
            ["p2", "p1", "p3"],
        ),
        (vec![key("_id", true), key("_id", true)], ["p3", "p2", "p1"]),
    ] {
        assert_eq!(sorted(&store, "Patient", &keys).await, want, "{keys:?}");
    }
    store.drop_schema().await.expect("drop");
}

/// P6.2i (**F-211**): a birth date in the last year, month or day of 9999 is on
/// or after 2020, whatever its precision.
#[tokio::test]
async fn a_birth_date_at_the_end_of_9999_is_after_2020() {
    let patient =
        |id: &str, date: &str| json!({"resourceType": "Patient", "id": id, "birthDate": date});
    let Some(store) = install(
        "fhir_mssql_sem_9999",
        &[
            patient("d", "9999-12-31"),
            patient("m", "9999-12"),
            patient("past", "1999"),
            patient("y", "9999"),
        ],
    )
    .await
    else {
        return;
    };
    expect(
        &store,
        "Patient",
        &[
            ("birthdate", "ge2020", &["d", "m", "y"]),
            ("birthdate", "gt2020", &["d", "m", "y"]),
            ("birthdate", "lt2020", &["past"]),
            ("birthdate", "9999", &["d", "m", "y"]),
        ],
    )
    .await;
    store.drop_schema().await.expect("drop");
}
