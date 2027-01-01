//! Finding 12: a date search looks at every date of a `Timing`, and a quantity
//! search looks at a `Range` (`P6.1`). The same cases on every port.

use serde_json::{Value, json};

fn documents() -> Vec<Value> {
    let obs = |id: &str, timing: Value| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
            "code": {"text": "x"}, "effectiveTiming": timing})
    };
    let years = |v: i32| json!({"value": v, "unit": "a", "system": "http://unitsofmeasure.org", "code": "a"});
    let condition = |id: &str, range: Value| {
        json!({"resourceType": "Condition", "id": id,
            "clinicalStatus": {"coding": [{"code": "active"}]},
            "subject": {"reference": "Patient/p1"}, "onsetRange": range})
    };
    vec![
        obs(
            "event",
            json!({"event": ["2019-01-01", "2021-06-01T10:00:00Z"]}),
        ),
        obs(
            "bounds",
            json!({"repeat": {"boundsPeriod": {"start": "2021-05-01", "end": "2021-07-01"}}}),
        ),
        obs("other", json!({"event": ["2020-02-02"]})),
        condition("fifties", json!({"low": years(50), "high": years(54)})),
        condition("from30", json!({"low": years(30)})),
        condition("to10", json!({"high": years(10)})),
    ]
}

const CASES: &[(&str, &str, &str, &[&str])] = &[
    ("Observation", "date", "2021-06-01", &["bounds", "event"]),
    ("Observation", "date", "2021", &["bounds", "event"]),
    ("Observation", "date", "lt2020", &["event"]),
    // `sa` and `eb` are about every date of the Timing.
    (
        "Observation",
        "date",
        "sa2018",
        &["bounds", "event", "other"],
    ),
    ("Observation", "date", "sa2020", &["bounds"]),
    ("Observation", "date", "eb2021", &["other"]),
    (
        "Observation",
        "date",
        "eb2022",
        &["bounds", "event", "other"],
    ),
    ("Observation", "date", "2019,sa2020", &["bounds", "event"]),
    ("Condition", "onset-age", "gt40", &["fifties", "from30"]),
    ("Condition", "onset-age", "ge54", &["fifties", "from30"]),
    ("Condition", "onset-age", "gt54", &["from30"]),
    ("Condition", "onset-age", "lt40", &["from30", "to10"]),
    ("Condition", "onset-age", "lt30", &["to10"]),
    ("Condition", "onset-age", "sa40", &["fifties"]),
    ("Condition", "onset-age", "eb40", &["to10"]),
    ("Condition", "onset-age", "52", &[]),
    (
        "Condition",
        "onset-age",
        "ne52",
        &["fifties", "from30", "to10"],
    ),
    (
        "Condition",
        "onset-age",
        "gt40|http://unitsofmeasure.org|a",
        &["fifties", "from30"],
    ),
    (
        "Condition",
        "onset-age",
        "gt40|http://unitsofmeasure.org|mo",
        &[],
    ),
    (
        "Condition",
        "onset-age",
        "sa40|http://unitsofmeasure.org|a",
        &["fifties"],
    ),
];

#[tokio::test]
async fn a_timing_is_searched_by_date_and_a_range_as_a_quantity() {
    let Some(dsn) = crate::common::dsn() else {
        return;
    };
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    let mut map =
        fhir_mssql_map::model::RelMap::from_gz_bytes(&std::fs::read(path).expect("asset"))
            .expect("relmap");
    map.resources
        .retain(|name, _| ["Observation", "Condition"].contains(&name.as_str()));
    map.schema = "timing_range".to_string();
    let store = fhir_mssql_store::mssql::MsSqlStore::connect(dsn, std::sync::Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("timing-range").await.expect("init");
    for doc in documents() {
        store
            .put(&doc, &fhir_mssql_store::Audit::default())
            .await
            .expect("seed");
    }
    for (rtype, name, value, want) in CASES {
        let params = [((*name).to_string(), (*value).to_string())];
        let mut found = store
            .search(rtype, &params, 100, 0)
            .await
            .unwrap_or_else(|e| panic!("{rtype}?{name}={value}: {e}"));
        found.sort();
        assert_eq!(found, *want, "{rtype}?{name}={value}");
    }
}
