//! Every search kind, prefix, modifier, sort and refusal, against live
//! PostgreSQL. Each assertion names the exact set of ids expected, so a
//! predicate that over-matches fails as loudly as one that under-matches.

use fhir_postgresql_map::model::TargetKind;
use fhir_postgresql_store::Store;
use fhir_postgresql_store::search::SortKey;
use serde_json::{Value, json};

use crate::support::{connect, fresh, params};

const TYPES: &[&str] = &[
    "Observation",
    "Organization",
    "Patient",
    "Practitioner",
    "RiskAssessment",
    "ValueSet",
];

async fn put_all(store: &Store, resources: &[Value]) {
    for r in resources {
        store.put(r).await.expect("put");
    }
}

async fn ids(store: &Store, rtype: &str, p: &[(&str, &str)]) -> Vec<String> {
    store
        .search(rtype, &params(p), 100, 0)
        .await
        .unwrap_or_else(|e| panic!("{rtype} {p:?}: {e}"))
}

/// Assert each `(parameter, value)` query returns exactly the listed ids.
async fn expect(store: &Store, rtype: &str, cases: &[(&str, &str, &[&str])]) {
    for (name, value, want) in cases {
        assert_eq!(
            ids(store, rtype, &[(name, value)]).await,
            *want,
            "{rtype}?{name}={value}"
        );
    }
}

/// Assert each query is refused, naming why, rather than answered.
async fn refused(store: &Store, rtype: &str, cases: &[(&str, &str, &str)]) {
    for (name, value, why) in cases {
        let err = store
            .search(rtype, &params(&[(name, value)]), 10, 0)
            .await
            .expect_err(&format!("{rtype}?{name}={value} must be refused"));
        assert!(
            err.to_string().contains(why),
            "{rtype}?{name}={value}: expected {why:?}, got {err}"
        );
    }
}

async fn sorted(store: &Store, rtype: &str, code: &str, descending: bool) -> Vec<String> {
    let key = SortKey {
        code: code.to_string(),
        descending,
    };
    store
        .search_full(rtype, &[], 100, 0, &[key], false)
        .await
        .unwrap_or_else(|e| panic!("sort {code}: {e}"))
        .ids
}

fn people() -> Vec<Value> {
    vec![
        json!({"resourceType": "Organization", "id": "o1", "name": "General Hospital"}),
        json!({"resourceType": "Practitioner", "id": "gp1", "name": [{"family": "House"}]}),
        json!({"resourceType": "Practitioner", "id": "gp2", "name": [{"family": "Grey"}]}),
        json!({"resourceType": "Patient", "id": "a", "gender": "female",
               "birthDate": "1980-03-15", "name": [{"family": "Smith"}],
               "identifier": [{"system": "http://acme.org", "value": "1"}],
               "generalPractitioner": [{"reference": "Practitioner/gp1"}],
               "managingOrganization": {"reference": "Organization/o1"}}),
        json!({"resourceType": "Patient", "id": "b", "gender": "male",
               "birthDate": "1990-01-01", "name": [{"family": "Brown"}],
               "identifier": [{"value": "2"}],
               "generalPractitioner": [{"reference": "Practitioner/gp2"}],
               "managingOrganization": {"reference": "Organization/o0"}}),
        json!({"resourceType": "Patient", "id": "c", "name": [{"family": "Adams"}]}),
    ]
}

#[tokio::test]
async fn ids_sorting_paging_and_totals() {
    let Some(store) = fresh("cov_sort", TYPES).await else {
        return;
    };
    put_all(&store, &people()).await;

    // Missing values sort last in both directions.
    assert_eq!(
        sorted(&store, "Patient", "birthdate", false).await,
        ["a", "b", "c"]
    );
    assert_eq!(
        sorted(&store, "Patient", "birthdate", true).await,
        ["b", "a", "c"]
    );
    assert_eq!(
        sorted(&store, "Patient", "gender", true).await,
        ["b", "a", "c"]
    );
    assert_eq!(
        sorted(&store, "Patient", "organization", false).await,
        ["b", "a", "c"]
    );
    assert_eq!(
        sorted(&store, "Patient", "_id", true).await,
        ["c", "b", "a"]
    );
    // a, b, c were written in that order.
    assert_eq!(
        sorted(&store, "Patient", "_lastUpdated", true).await,
        ["c", "b", "a"]
    );

    for (code, why) in [
        ("nope", "unsupported sort parameter"),
        ("family", "not a base-table parameter"),
    ] {
        let key = SortKey {
            code: code.to_string(),
            descending: false,
        };
        let err = store
            .search_full("Patient", &[], 10, 0, &[key], false)
            .await
            .expect_err("sort must be refused, not silently ignored");
        assert!(err.to_string().contains(why), "{code}: {err}");
    }

    // _total counts every match; the cursor narrows only the page.
    let page = store
        .search_page("Patient", &[], 1, 0, &[], true, Some("a"))
        .await
        .expect("cursor");
    assert_eq!(page.ids, ["b"]);
    assert_eq!(page.total, Some(3));
    let page = store
        .search_page(
            "Patient",
            &params(&[("gender", "female,male")]),
            10,
            0,
            &[],
            true,
            Some("a"),
        )
        .await
        .expect("filtered cursor");
    assert_eq!(page.ids, ["b"]);
    assert_eq!(page.total, Some(2));
    let no_total = store
        .search_full("Patient", &[], 10, 0, &[], false)
        .await
        .expect("no total");
    assert_eq!(no_total.total, None);

    expect(
        &store,
        "Patient",
        &[
            ("_id", "c,a", &["a", "c"]),
            ("_lastUpdated", "gt2000-01-01", &["a", "b", "c"]),
            ("_lastUpdated", "lt2000-01-01", &[]),
            ("_lastUpdated", "lt2000,ge2000", &["a", "b", "c"]),
        ],
    )
    .await;
    refused(
        &store,
        "Patient",
        &[
            ("_id:not", "a", "unsupported modifier or chain"),
            (
                "_lastUpdated:missing",
                "true",
                "unsupported modifier or chain",
            ),
            ("_lastUpdated", "yesterday", "invalid date value"),
        ],
    )
    .await;
    let err = store
        .search("Nope", &[], 10, 0)
        .await
        .expect_err("unknown type");
    assert!(err.to_string().contains("unknown resource type"), "{err}");
    let err = store
        .explain_generic_for_test("Nope", &[])
        .await
        .expect_err("unknown type");
    assert!(err.to_string().contains("unknown resource type"), "{err}");
}

#[tokio::test]
async fn string_and_token_modifiers() {
    let Some(store) = fresh("cov_token", TYPES).await else {
        return;
    };
    put_all(&store, &people()).await;

    expect(
        &store,
        "Patient",
        &[
            ("family:text", "smi", &["a"]),
            // LIKE metacharacters are data, not wildcards.
            ("family:contains", "%", &[]),
            ("family:contains", "_", &[]),
            // An empty prefix constrains nothing beyond presence.
            ("family", "", &["a", "b", "c"]),
            ("identifier", "http://acme.org|1", &["a"]),
            ("identifier", "http://acme.org|", &["a"]),
            // `|code` means "no system", so it must not find a's value.
            ("identifier", "|2", &["b"]),
            ("identifier", "|1", &[]),
            // A bare code element has no system to match.
            ("gender", "|female", &["a"]),
            ("gender", "http://x|female", &[]),
        ],
    )
    .await;
    refused(
        &store,
        "Patient",
        &[
            ("family:missing", "true", "unsupported modifier :missing"),
            // Ignoring `:not` would return the opposite set (F-109).
            ("gender:not", "female", "unsupported modifier :not"),
            ("birthdate:exact", "1980", "unsupported modifier :exact"),
        ],
    )
    .await;
    refused(
        &store,
        "Observation",
        &[("value-canonical", "http://example.org", "is not supported")],
    )
    .await;

    // A map generated before folded columns existed searches with ILIKE:
    // case-insensitive, wildcards still escaped.
    let mut legacy = store.map().clone();
    for def in &mut legacy.resources.get_mut("Patient").expect("Patient").search {
        for t in &mut def.targets {
            if let TargetKind::Str { norm, .. } = &mut t.kind {
                *norm = None;
            }
        }
    }
    let legacy = connect(legacy).await;
    expect(
        &legacy,
        "Patient",
        &[
            ("family", "sMi", &["a"]),
            ("family:text", "bro", &["b"]),
            ("family:contains", "MIT", &["a"]),
            ("family:exact", "Smith", &["a"]),
            ("family:exact", "smith", &[]),
            ("family", "%", &[]),
            ("family:contains", "_", &[]),
        ],
    )
    .await;
    refused(
        &legacy,
        "Patient",
        &[("family:missing", "true", "unsupported modifier :missing")],
    )
    .await;
}

#[tokio::test]
async fn date_prefixes_on_points_and_periods() {
    let Some(store) = fresh("cov_date", TYPES).await else {
        return;
    };
    put_all(&store, &people()).await;

    // Points (birthDate); `c` has none and matches no comparison.
    expect(
        &store,
        "Patient",
        &[
            ("birthdate", "eq1980", &["a"]),
            ("birthdate", "ne1980", &["b"]),
            ("birthdate", "lt1990", &["a"]),
            ("birthdate", "le1980", &["a"]),
            ("birthdate", "gt1980", &["b"]),
            ("birthdate", "ge1990-01-01", &["b"]),
            ("birthdate", "sa1980", &["b"]),
            ("birthdate", "eb1990", &["a"]),
            ("birthdate", "gt1980-03-15", &["b"]),
        ],
    )
    .await;
    refused(
        &store,
        "Patient",
        &[
            ("birthdate", "ap1980", "unsupported date prefix"),
            ("birthdate", "1980-13", "invalid date value"),
        ],
    )
    .await;

    // Periods: `past` is closed, `open` has no end.
    put_all(
        &store,
        &[
            json!({"resourceType": "Observation", "id": "past", "status": "final",
                   "code": {"text": "x"},
                   "effectivePeriod": {"start": "2020-02-01", "end": "2020-11-30"}}),
            json!({"resourceType": "Observation", "id": "open", "status": "final",
                   "code": {"text": "x"},
                   "effectivePeriod": {"start": "2022-01-01"}}),
        ],
    )
    .await;
    expect(
        &store,
        "Observation",
        &[
            ("date", "eq2020", &["past"]),
            ("date", "ne2020", &["open"]),
            ("date", "lt2021", &["past"]),
            ("date", "le2020", &["past"]),
            ("date", "eb2021", &["past"]),
            ("date", "gt2021", &["open"]),
            ("date", "ge2021", &["open"]),
            ("date", "sa2021", &["open"]),
            // An open-ended period never "ends before" anything.
            ("date", "eb2099", &["past"]),
            // It does overlap any later range.
            ("date", "2030", &["open"]),
        ],
    )
    .await;

    // A full timestamp is a one-second window.
    store
        .put(
            &json!({"resourceType": "Observation", "id": "instant", "status": "final",
                     "code": {"text": "x"},
                     "effectiveDateTime": "2019-06-15T10:30:00Z"}),
        )
        .await
        .expect("put");
    expect(
        &store,
        "Observation",
        &[
            ("date", "2019-06-15T10:30:00Z", &["instant"]),
            ("date", "2019-06-15T10:30:01Z", &[]),
            ("date", "2019-06-15T10:29:59Z", &[]),
            (
                "date",
                "sa2019-06-15T10:29:59Z",
                &["instant", "open", "past"],
            ),
            ("date", "le2019-06-15T10:30:00Z", &["instant"]),
        ],
    )
    .await;
}

#[tokio::test]
async fn later_than_does_not_match_an_earlier_point_or_a_missing_date() {
    let Some(store) = fresh("cov_date_gt", TYPES).await else {
        return;
    };
    put_all(
        &store,
        &[
            json!({"resourceType": "Observation", "id": "old", "status": "final",
                   "code": {"text": "x"}, "effectiveDateTime": "2000-01-01"}),
            json!({"resourceType": "Observation", "id": "undated", "status": "final",
                   "code": {"text": "x"}}),
        ],
    )
    .await;
    expect(
        &store,
        "Observation",
        &[("date", "gt2020", &[]), ("date", "ge2020", &[])],
    )
    .await;
}

#[tokio::test]
async fn a_period_without_a_start_is_earlier_than_any_date() {
    let Some(store) = fresh("cov_date_lt", TYPES).await else {
        return;
    };
    store
        .put(
            &json!({"resourceType": "Observation", "id": "until", "status": "final",
                     "code": {"text": "x"}, "effectivePeriod": {"end": "2000-01-01"}}),
        )
        .await
        .expect("put");
    expect(&store, "Observation", &[("date", "lt2020", &["until"])]).await;
}

#[tokio::test]
async fn an_escaped_comma_is_part_of_the_value() {
    let Some(store) = fresh("cov_escape", TYPES).await else {
        return;
    };
    store
        .put(&json!({"resourceType": "Patient", "id": "jr",
                     "name": [{"family": "Smith, Jr"}]}))
        .await
        .expect("put");
    expect(
        &store,
        "Patient",
        &[("family:exact", r"Smith\, Jr", &["jr"])],
    )
    .await;
}

/// An absent date matches no prefix; a Period missing one bound is unbounded
/// on that side, including under `eq` and `ne`.
#[tokio::test]
async fn open_periods_and_absent_dates_under_every_prefix() {
    let Some(store) = fresh("cov_date_open", TYPES).await else {
        return;
    };
    put_all(
        &store,
        &[
            json!({"resourceType": "Observation", "id": "from", "status": "final",
                   "code": {"text": "x"}, "effectivePeriod": {"start": "2000-01-01"}}),
            json!({"resourceType": "Observation", "id": "undated", "status": "final",
                   "code": {"text": "x"}}),
            json!({"resourceType": "Observation", "id": "until", "status": "final",
                   "code": {"text": "x"}, "effectivePeriod": {"end": "2000-01-01"}}),
        ],
    )
    .await;
    expect(
        &store,
        "Observation",
        &[
            ("date", "eq1990", &["until"]),
            ("date", "ne1990", &["from"]),
            ("date", "eq2010", &["from"]),
            ("date", "ne2010", &["until"]),
            ("date", "lt1990", &["until"]),
            ("date", "le1990", &["until"]),
            ("date", "gt2010", &["from"]),
            ("date", "ge2010", &["from"]),
            ("date", "sa1990", &["from"]),
            ("date", "eb2010", &["until"]),
        ],
    )
    .await;
}

/// A Period.end of partial precision covers the whole year, month or day.
#[tokio::test]
async fn a_partial_period_end_covers_its_whole_precision() {
    let Some(store) = fresh("cov_date_partial", TYPES).await else {
        return;
    };
    let period = |id: &str, start: &str, end: &str| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"}, "effectivePeriod": {"start": start, "end": end}})
    };
    put_all(
        &store,
        &[
            period("day", "2018-01-01", "2018-02-15"),
            period("month", "2018-01", "2018-02"),
            period("year", "2017", "2018"),
        ],
    )
    .await;
    expect(
        &store,
        "Observation",
        &[
            ("date", "2018-02-15", &["day", "month", "year"]),
            ("date", "2018-02-28", &["month", "year"]),
            ("date", "2018-03-01", &["year"]),
            ("date", "2019-01-01", &[]),
            ("date", "ne2018-02-28", &["day"]),
            ("date", "ge2018-02-28", &["month", "year"]),
            ("date", "gt2018-02-15T12:00:00Z", &["day", "month", "year"]),
            ("date", "gt2018-02", &["year"]),
            ("date", "eb2018-02-28", &["day"]),
            ("date", "eb2018-03-01", &["day", "month"]),
        ],
    )
    .await;
}

/// `\,` is a literal comma wherever a value is split into OR alternatives.
#[tokio::test]
async fn escaped_commas_in_every_split_value() {
    let Some(store) = fresh("cov_escape_all", TYPES).await else {
        return;
    };
    put_all(&store, &people()).await;
    store
        .put(&json!({"resourceType": "Patient", "id": "jr",
                     "identifier": [{"system": "http://acme.org", "value": "x,y"}]}))
        .await
        .expect("put");
    expect(
        &store,
        "Patient",
        &[
            ("identifier", r"x\,y", &["jr"]),
            ("identifier", r"http://acme.org|x\,y", &["jr"]),
            ("identifier", r"x\,y,2", &["b", "jr"]),
            // One value, `a,b`, which is no one's id; not `a` or `b`.
            ("_id", r"a\,b", &[]),
        ],
    )
    .await;
    refused(
        &store,
        "Patient",
        &[("_lastUpdated", r"2000\,2001", "invalid date value")],
    )
    .await;
}

/// Numbers and quantities sort by magnitude, not by their digits.
#[tokio::test]
async fn quantities_sort_numerically() {
    let Some(store) = fresh("cov_sort_num", TYPES).await else {
        return;
    };
    let quantity = |id: &str, value: i64| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"}, "valueQuantity": {"value": value}})
    };
    put_all(&store, &[quantity("ten", 10), quantity("nine", 9)]).await;
    assert_eq!(
        sorted(&store, "Observation", "value-quantity", false).await,
        ["nine", "ten"]
    );
}

#[tokio::test]
async fn number_quantity_and_uri() {
    let Some(store) = fresh("cov_number", TYPES).await else {
        return;
    };
    put_all(
        &store,
        &[
            json!({"resourceType": "Observation", "id": "q1", "status": "final",
                   "code": {"text": "x"},
                   "valueQuantity": {"value": 5.04, "system": "http://unitsofmeasure.org", "code": "mg"}}),
            json!({"resourceType": "Observation", "id": "q2", "status": "final",
                   "code": {"text": "x"},
                   "valueQuantity": {"value": 7, "system": "http://other.org", "code": "g"}}),
            json!({"resourceType": "RiskAssessment", "id": "low", "status": "final",
                   "subject": {"reference": "Patient/a"},
                   "prediction": [{"probabilityDecimal": 0.25}]}),
            json!({"resourceType": "RiskAssessment", "id": "high", "status": "final",
                   "subject": {"reference": "Patient/a"},
                   "prediction": [{"probabilityDecimal": 0.75}]}),
            json!({"resourceType": "ValueSet", "id": "v1", "status": "active",
                   "url": "http://example.org/vs/b"}),
            json!({"resourceType": "ValueSet", "id": "v2", "status": "active",
                   "url": "http://example.org/vs/a"}),
        ],
    )
    .await;

    expect(
        &store,
        "Observation",
        &[
            // F-110: `5.0` covers [4.95, 5.05).
            ("value-quantity", "5.0", &["q1"]),
            ("value-quantity", "ne5.0", &["q2"]),
            ("value-quantity", "5.00", &[]),
            ("value-quantity", "lt7", &["q1"]),
            ("value-quantity", "le7", &["q1", "q2"]),
            ("value-quantity", "ge5||g", &["q2"]),
            ("value-quantity", "ge5|http://unitsofmeasure.org", &["q1"]),
            ("value-quantity", "ge5|http://unitsofmeasure.org|g", &[]),
        ],
    )
    .await;
    assert_eq!(
        sorted(&store, "Observation", "value-quantity", true).await,
        ["q2", "q1"]
    );
    refused(
        &store,
        "Observation",
        &[
            ("value-quantity", "heavy", "invalid number value"),
            ("value-quantity:exact", "5", "unsupported modifier :exact"),
        ],
    )
    .await;

    expect(
        &store,
        "RiskAssessment",
        &[
            ("probability", "0.25", &["low"]),
            ("probability", "gt0.5", &["high"]),
            ("probability", "ne0.25", &["high"]),
        ],
    )
    .await;
    refused(
        &store,
        "RiskAssessment",
        &[("probability", "1; DROP TABLE x", "invalid number value")],
    )
    .await;

    expect(
        &store,
        "ValueSet",
        &[
            ("url", "http://example.org/vs/a", &["v2"]),
            ("url", "http://example.org/vs", &[]),
            ("url:below", "http://example.org/vs", &["v1", "v2"]),
            ("url:below", "http://example.org/vs/", &["v1", "v2"]),
            ("url:below", "http://example.org/vs/a", &["v2"]),
            ("url:below", "http://example.org/v", &[]),
            ("url:below", "HTTP://EXAMPLE.ORG/VS", &[]),
        ],
    )
    .await;
    assert_eq!(sorted(&store, "ValueSet", "url", false).await, ["v2", "v1"]);
    refused(
        &store,
        "ValueSet",
        &[
            (
                "url:above",
                "http://example.org",
                "unsupported modifier :above",
            ),
            ("url:below", "", ":below requires a non-empty URI"),
        ],
    )
    .await;
}

fn observation(id: &str, subject: &str, performer: &str) -> Value {
    json!({"resourceType": "Observation", "id": id, "status": "final",
           "code": {"text": "x"},
           "subject": {"reference": subject},
           "performer": [{"reference": performer}]})
}

#[tokio::test]
async fn references_chains_and_includes() {
    let Some(store) = fresh("cov_ref", TYPES).await else {
        return;
    };
    put_all(&store, &people()).await;
    put_all(
        &store,
        &[
            observation("pa", "Patient/a", "Practitioner/gp1"),
            observation("pb", "Patient/b", "Practitioner/gp2"),
            // Same logical id as patient `a`, different type (F-108).
            observation("grp", "Group/a", "Organization/o1"),
            observation("ext", "http://elsewhere.org/fhir/Patient/9", "Patient/a"),
        ],
    )
    .await;

    expect(
        &store,
        "Observation",
        &[
            ("subject", "Patient/a", &["pa"]),
            ("subject", "a", &["grp", "pa"]),
            ("patient", "a", &["pa"]),
            ("patient", "Group/a", &[]),
            ("subject:Patient", "a", &["pa"]),
            ("subject:Group", "Patient/a", &[]),
            ("subject", "http://elsewhere.org/fhir/Patient/9", &["ext"]),
            ("performer", "Practitioner/gp2", &["pb"]),
            // Chains, onto both base and child-table references.
            ("subject:Patient.family", "smi", &["pa"]),
            ("patient:Patient.gender", "male", &["pb"]),
            ("performer:Practitioner.family", "house", &["pa"]),
            // `patient` can never point at a Practitioner.
            ("patient:Practitioner.family", "house", &[]),
        ],
    )
    .await;
    refused(
        &store,
        "Observation",
        &[
            (
                "subject:missing",
                "true",
                "unsupported search modifier :missing",
            ),
            (
                "subject:Patient",
                "http://elsewhere.org/fhir/Patient/9",
                "cannot be combined",
            ),
            ("subject.family", "x", "needs an explicit type"),
            ("nope:Patient.family", "x", "unsupported search parameter"),
            ("subject:Spaceship.family", "x", "unknown chain target type"),
            ("status:Patient.family", "x", "is not a reference parameter"),
            (
                "subject:Patient.organization:Organization.name",
                "x",
                "deeper than one hop",
            ),
        ],
    )
    .await;

    let all: Vec<String> = ["pa", "pb", "grp", "ext"].map(String::from).to_vec();
    let include = async |param: &str| {
        let mut refs = store
            .refs_of("Observation", &all, param)
            .await
            .expect("refs_of");
        refs.sort();
        refs
    };
    let pair = |t: &str, i: &str| (t.to_string(), i.to_string());
    assert_eq!(
        include("subject").await,
        [
            pair("Group", "a"),
            pair("Patient", "a"),
            pair("Patient", "b")
        ]
    );
    // `patient` must not include the Group.
    assert_eq!(
        include("patient").await,
        [pair("Patient", "a"), pair("Patient", "b")]
    );
    assert_eq!(
        include("performer").await,
        [
            pair("Organization", "o1"),
            pair("Patient", "a"),
            pair("Practitioner", "gp1"),
            pair("Practitioner", "gp2"),
        ]
    );
    // Only the ids asked for contribute.
    assert_eq!(
        store
            .refs_of("Observation", &["pb".to_string()], "subject")
            .await
            .expect("refs_of"),
        [pair("Patient", "b")]
    );
    assert!(include("status").await.is_empty());
    for (param, why) in [
        ("nope", "unknown _include parameter"),
        ("code-value-date", "has no reference targets"),
    ] {
        let err = store
            .refs_of("Observation", &all, param)
            .await
            .expect_err("refs_of must refuse");
        assert!(err.to_string().contains(why), "{param}: {err}");
    }
}
