//! What each search parameter type, modifier and prefix actually returns.
//!
//! Every assertion is about the ids a live server hands back, chosen so that the
//! neighbouring wrong predicate (inclusive for exclusive, folded for exact, any
//! type for the declared one) returns a different set.

use fhir_mariadb_map::model::{RelMap, TargetKind};
use fhir_mariadb_store::StoreError;
use fhir_mariadb_store::mariadb::MariaDbStore;
use fhir_mariadb_store::mariadb_search::SortKey;
use serde_json::json;

use crate::support::{connect, ids, installed, params, put, refused, sampled};

const NONE: [&str; 0] = [];

async fn people(schema: &str) -> Option<(RelMap, MariaDbStore)> {
    let map = sampled(
        schema,
        &["Patient", "Practitioner", "Organization", "Observation"],
    );
    let store = installed(&map).await?;
    put(
        &store,
        json!({"resourceType": "Organization", "id": "o1", "name": "Acme Clinic"}),
    )
    .await;
    put(
        &store,
        json!({"resourceType": "Practitioner", "id": "d1",
        "name": [{"family": "Welby"}]}),
    )
    .await;
    put(
        &store,
        json!({"resourceType": "Patient", "id": "a", "active": true,
        "gender": "female", "birthDate": "1980-05-10",
        "identifier": [{"system": "urn:mrn", "value": "123"}],
        "name": [{"family": "Müller"}],
        "generalPractitioner": [{"reference": "Practitioner/d1"}],
        "managingOrganization": {"reference": "Organization/o1"}}),
    )
    .await;
    put(
        &store,
        json!({"resourceType": "Patient", "id": "b", "active": false,
        "gender": "male", "birthDate": "1990-01-01",
        "identifier": [{"value": "123"}],
        "name": [{"family": "Mulder%x"}]}),
    )
    .await;
    put(
        &store,
        json!({"resourceType": "Patient", "id": "c",
        "birthDate": "2000-12-31",
        "identifier": [{"system": "urn:other", "value": "999"}],
        "name": [{"family": "Zed"}]}),
    )
    .await;
    put(&store, json!({"resourceType": "Patient", "id": "d"})).await;

    let obs = |id: &str, subject: &str, value: &str, code: &str| {
        let mut o: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"resourceType": "Observation", "id": "{id}", "status": "final",
                "code": {{"text": "x"}},
                "valueQuantity": {{"value": {value}, "system": "http://unitsofmeasure.org",
                                  "code": "{code}"}}}}"#
        ))
        .expect("fixture");
        o["subject"] = json!({"reference": subject});
        o
    };
    let mut o1 = obs("o-a", "Patient/a", "5.0", "mg");
    o1["performer"] = json!([{"reference": "Practitioner/d1"}]);
    put(&store, o1).await;
    put(&store, obs("o-g", "Group/a", "5.04", "g")).await;
    put(
        &store,
        obs("o-url", "http://elsewhere.example/Patient/9", "7", "mg"),
    )
    .await;
    Some((map, store))
}

#[tokio::test]
async fn string_search_folds_unless_exact_and_escapes_wildcards() {
    let Some((_, s)) = people("fm_sem_string").await else {
        return;
    };
    let p = "Patient";
    // Default is a folded prefix match: no accent, no case.
    assert_eq!(ids(&s, p, &[("family", "mull")]).await, ["a"]);
    assert_eq!(ids(&s, p, &[("family", "MUL")]).await, ["a", "b"]);
    assert_eq!(ids(&s, p, &[("family:text", "müll")]).await, ["a"]);
    assert_eq!(ids(&s, p, &[("family", "uller")]).await, NONE);
    assert_eq!(ids(&s, p, &[("family:contains", "ULLE")]).await, ["a"]);
    // :exact is the literal stored string (case and accents: see the
    // `collation` tests below).
    assert_eq!(ids(&s, p, &[("family:exact", "Müller")]).await, ["a"]);
    assert_eq!(ids(&s, p, &[("family:exact", "Mül")]).await, NONE);
    // A wildcard in the term is a character, not a wildcard.
    assert_eq!(ids(&s, p, &[("family:contains", "%")]).await, ["b"]);
    assert_eq!(ids(&s, p, &[("family:contains", "_")]).await, NONE);
    // An empty term constrains only to "has a value".
    assert_eq!(ids(&s, p, &[("family", "")]).await, ["a", "b", "c"]);
    // Comma is OR; repeating a parameter is AND.
    assert_eq!(ids(&s, p, &[("family", "zed,mull")]).await, ["a", "c"]);
    assert_eq!(
        ids(&s, p, &[("family", "mu"), ("family:contains", "der")]).await,
        ["b"]
    );
    refused(
        &s,
        p,
        &[("family:above", "x")],
        "unsupported modifier :above",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

/// A map generated before folding existed has no `_norm` columns to search.
#[tokio::test]
async fn a_map_without_folded_columns_still_honours_the_string_modifiers() {
    let Some((mut map, s)) = people("fm_sem_unfolded").await else {
        return;
    };
    for def in &mut map.resources.get_mut("Patient").expect("Patient").search {
        for t in &mut def.targets {
            if let TargetKind::Str { norm, .. } = &mut t.kind {
                *norm = None;
            }
        }
    }
    let old = connect(&map).await;
    let p = "Patient";
    assert_eq!(ids(&old, p, &[("family", "Müll")]).await, ["a"]);
    assert_eq!(ids(&old, p, &[("family:text", "Muld")]).await, ["b"]);
    assert_eq!(ids(&old, p, &[("family:contains", "lle")]).await, ["a"]);
    assert_eq!(ids(&old, p, &[("family:contains", "%")]).await, ["b"]);
    assert_eq!(ids(&old, p, &[("family:exact", "Zed")]).await, ["c"]);
    assert_eq!(ids(&old, p, &[("family:exact", "Ze")]).await, NONE);
    refused(
        &old,
        p,
        &[("family:below", "x")],
        "unsupported modifier :below",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn token_search_distinguishes_system_forms_and_booleans() {
    let Some((_, s)) = people("fm_sem_token").await else {
        return;
    };
    let p = "Patient";
    assert_eq!(ids(&s, p, &[("identifier", "123")]).await, ["a", "b"]);
    assert_eq!(ids(&s, p, &[("identifier", "urn:mrn|123")]).await, ["a"]);
    // "|code" means "with no system".
    assert_eq!(ids(&s, p, &[("identifier", "|123")]).await, ["b"]);
    // "system|" means "any code in that system".
    assert_eq!(ids(&s, p, &[("identifier", "urn:other|")]).await, ["c"]);
    assert_eq!(ids(&s, p, &[("identifier", "urn:other|123")]).await, NONE);
    // A bare code element has no system to qualify.
    assert_eq!(ids(&s, p, &[("gender", "|female")]).await, ["a"]);
    assert_eq!(ids(&s, p, &[("gender", "urn:x|female")]).await, NONE);
    // Booleans are TINYINT: only the two FHIR literals may match.
    assert_eq!(ids(&s, p, &[("active", "true")]).await, ["a"]);
    assert_eq!(ids(&s, p, &[("active", "false")]).await, ["b"]);
    assert_eq!(ids(&s, p, &[("active", "yes")]).await, NONE);
    assert_eq!(ids(&s, p, &[("active", "0")]).await, NONE);
    // Dropping a modifier would return the opposite set.
    refused(
        &s,
        p,
        &[("gender:not", "male")],
        "unsupported modifier :not",
    )
    .await;
    refused(&s, p, &[("nonsense", "1")], "unsupported search parameter").await;
    // A parameter the generator could not compile says so, and why.
    refused(
        &s,
        "Observation",
        &[("value-canonical", "http://example.org")],
        "is not supported: ",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn date_prefixes_on_a_point_date_are_inclusive_or_exclusive_as_specified() {
    let Some((_, s)) = people("fm_sem_date").await else {
        return;
    };
    // b is born exactly on the searched day; d has no birth date and never matches.
    for (q, want) in [
        ("1990-01-01", &["b"][..]),
        ("eq1990-01-01", &["b"]),
        ("ne1990-01-01", &["a", "c"]),
        ("lt1990-01-01", &["a"]),
        ("eb1990-01-01", &["a"]),
        ("le1990-01-01", &["a", "b"]),
        ("gt1990-01-01", &["c"]),
        ("sa1990-01-01", &["c"]),
        ("ge1990-01-01", &["b", "c"]),
        ("1990", &["b"]),
        ("1980,2000", &["a", "c"]),
    ] {
        assert_eq!(ids(&s, "Patient", &[("birthdate", q)]).await, want, "{q}");
    }
    refused(
        &s,
        "Patient",
        &[("birthdate", "soon")],
        "invalid date value",
    )
    .await;
    refused(
        &s,
        "Patient",
        &[("birthdate", "ap1990")],
        "unsupported date prefix",
    )
    .await;

    let all = ["a", "b", "c", "d"];
    assert_eq!(ids(&s, "Patient", &[("_lastUpdated", "gt2000")]).await, all);
    assert_eq!(
        ids(&s, "Patient", &[("_lastUpdated", "lt2000")]).await,
        NONE
    );
    assert_eq!(
        ids(&s, "Patient", &[("_lastUpdated", "lt2000,ge2000")]).await,
        all
    );
    assert_eq!(ids(&s, "Patient", &[("_id", "c,a,zz")]).await, ["a", "c"]);
    refused(
        &s,
        "Patient",
        &[("_id:exact", "a")],
        "unsupported modifier or chain",
    )
    .await;
    refused(
        &s,
        "Patient",
        &[("_lastUpdated.x", "a")],
        "unsupported modifier or chain",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn quantity_search_honours_precision_system_and_code() {
    let Some((_, s)) = people("fm_sem_quantity").await else {
        return;
    };
    let o = "Observation";
    let q = "value-quantity";
    let ucum = "http://unitsofmeasure.org";
    // "5.0" stands for [4.95, 5.05); "5.00" is narrower and excludes 5.04.
    assert_eq!(ids(&s, o, &[(q, "5.0")]).await, ["o-a", "o-g"]);
    assert_eq!(ids(&s, o, &[(q, "5.00")]).await, ["o-a"]);
    assert_eq!(ids(&s, o, &[(q, "ne5.00")]).await, ["o-g", "o-url"]);
    assert_eq!(ids(&s, o, &[(q, &format!("5.0|{ucum}|g"))]).await, ["o-g"]);
    assert_eq!(ids(&s, o, &[(q, "5.0||mg")]).await, ["o-a"]);
    assert_eq!(ids(&s, o, &[(q, "5.0|urn:other|mg")]).await, NONE);
    assert_eq!(ids(&s, o, &[(q, &format!("ge7|{ucum}"))]).await, ["o-url"]);
    // Exponent notation must not be truncated to its mantissa by CAST.
    assert_eq!(ids(&s, o, &[(q, "gt6e0")]).await, ["o-url"]);
    assert_eq!(ids(&s, o, &[(q, "gt1e1")]).await, NONE);
    refused(&s, o, &[(q, "heavy|u|mg")], "invalid number value").await;
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn reference_search_keeps_the_target_type() {
    let Some((mut map, s)) = people("fm_sem_ref").await else {
        return;
    };
    let o = "Observation";
    assert_eq!(ids(&s, o, &[("subject", "Patient/a")]).await, ["o-a"]);
    assert_eq!(ids(&s, o, &[("subject", "Group/a")]).await, ["o-g"]);
    assert_eq!(ids(&s, o, &[("subject", "a")]).await, ["o-a", "o-g"]);
    assert_eq!(ids(&s, o, &[("subject:Group", "a")]).await, ["o-g"]);
    assert_eq!(ids(&s, o, &[("subject:Patient", "Group/a")]).await, NONE);
    // `patient` is restricted to Patient: Group/a must not leak in.
    assert_eq!(ids(&s, o, &[("patient", "a")]).await, ["o-a"]);
    assert_eq!(ids(&s, o, &[("patient", "Group/a")]).await, NONE);
    assert_eq!(ids(&s, o, &[("patient:Group", "a")]).await, NONE);
    assert_eq!(
        ids(&s, o, &[("subject", "http://elsewhere.example/Patient/9")]).await,
        ["o-url"]
    );
    // A reference held in a child table.
    assert_eq!(
        ids(&s, o, &[("performer", "Practitioner/d1")]).await,
        ["o-a"]
    );
    refused(
        &s,
        o,
        &[("subject:Patient", "urn:uuid:1")],
        "cannot be combined",
    )
    .await;
    refused(&s, o, &[("subject:missing", "true")], "modifier :missing").await;

    // A target that declares no types constrains by id alone.
    for def in &mut map.resources.get_mut(o).expect("Observation").search {
        for t in &mut def.targets {
            if let TargetKind::Reference { types, .. } = &mut t.kind {
                types.clear();
            }
        }
    }
    let untyped = connect(&map).await;
    assert_eq!(ids(&untyped, o, &[("patient", "a")]).await, ["o-a", "o-g"]);
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn one_hop_chains_apply_the_rest_to_the_referenced_type() {
    let Some((_, s)) = people("fm_sem_chain").await else {
        return;
    };
    let o = "Observation";
    // Group/a shares the id, and must not match a Patient chain.
    assert_eq!(
        ids(&s, o, &[("subject:Patient.family", "mull")]).await,
        ["o-a"]
    );
    assert_eq!(ids(&s, o, &[("subject:Patient.family", "zed")]).await, NONE);
    assert_eq!(
        ids(&s, o, &[("subject:Patient.gender", "female")]).await,
        ["o-a"]
    );
    // The reference itself in a child table, on both sides of the hop.
    assert_eq!(
        ids(&s, o, &[("performer:Practitioner.family", "welby")]).await,
        ["o-a"]
    );
    assert_eq!(
        ids(
            &s,
            "Patient",
            &[("general-practitioner:Practitioner.family", "welby")]
        )
        .await,
        ["a"]
    );
    assert_eq!(
        ids(&s, "Patient", &[("organization:Organization.name", "acme")]).await,
        ["a"]
    );
    // A type the reference cannot point at matches nothing, not everything.
    assert_eq!(
        ids(&s, o, &[("patient:Organization.name", "acme")]).await,
        NONE
    );

    refused(&s, o, &[("subject.family", "x")], "needs an explicit type").await;
    refused(
        &s,
        o,
        &[("nope:Patient.family", "x")],
        "unsupported search parameter",
    )
    .await;
    refused(
        &s,
        o,
        &[("subject:Device.name", "x")],
        "unknown chain target type",
    )
    .await;
    refused(
        &s,
        o,
        &[("status:Patient.family", "x")],
        "is not a reference parameter",
    )
    .await;
    refused(
        &s,
        o,
        &[("subject:Patient.organization:Organization.name", "x")],
        "deeper than one hop",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

fn by(code: &str, descending: bool) -> SortKey {
    SortKey {
        code: code.to_string(),
        descending,
    }
}

async fn sorted(s: &MariaDbStore, rtype: &str, key: SortKey) -> Vec<String> {
    s.search_full(rtype, &[], 100, 0, &[key], false)
        .await
        .expect("sorted search")
        .ids
}

#[tokio::test]
async fn sorting_puts_missing_values_last_and_the_cursor_leaves_the_total_alone() {
    let Some((_, s)) = people("fm_sem_sort").await else {
        return;
    };
    let p = "Patient";
    assert_eq!(
        sorted(&s, p, by("birthdate", false)).await,
        ["a", "b", "c", "d"]
    );
    assert_eq!(
        sorted(&s, p, by("birthdate", true)).await,
        ["c", "b", "a", "d"]
    );
    assert_eq!(
        sorted(&s, p, by("gender", false)).await,
        ["a", "b", "c", "d"]
    );
    assert_eq!(
        sorted(&s, p, by("gender", true)).await,
        ["b", "a", "c", "d"]
    );
    assert_eq!(sorted(&s, p, by("_id", true)).await, ["d", "c", "b", "a"]);
    // Written in this order, so `_lastUpdated` descending reverses it.
    assert_eq!(
        sorted(&s, p, by("_lastUpdated", true)).await,
        ["d", "c", "b", "a"]
    );
    // `name` searches `name` and `alias`, so it is no sort key (P6.3d).
    let by_name = s
        .search_full("Organization", &[], 100, 0, &[by("name", false)], false)
        .await;
    assert!(
        matches!(&by_name, Err(StoreError::Unsupported(m)) if m.contains("more than one element")),
        "{by_name:?}"
    );
    // Reference sorts by target id; here all that is checked is nulls-last.
    assert_eq!(sorted(&s, p, by("organization", true)).await[0], "a");
    assert_eq!(
        sorted(&s, "Observation", by("value-quantity", true)).await[0],
        "o-url"
    );

    for (key, needle) in [
        ("shoe-size", "unsupported sort"),
        ("family", "not a base-table"),
    ] {
        match s.search_full(p, &[], 10, 0, &[by(key, false)], false).await {
            Err(StoreError::Unsupported(m)) => assert!(m.contains(needle), "{m}"),
            other => panic!("sort by {key}: {other:?}"),
        }
    }

    // The keyset cursor narrows the page, never _total, with and without filters.
    let page = s
        .search_page(p, &[], 2, 0, &[], true, Some("b"))
        .await
        .expect("cursor");
    assert_eq!(page.ids, ["c", "d"]);
    assert_eq!(page.total, Some(4));
    let page = s
        .search_page(
            p,
            &params(&[("identifier", "123,999")]),
            10,
            0,
            &[],
            true,
            Some("a"),
        )
        .await
        .expect("cursor with filter");
    assert_eq!(page.ids, ["b", "c"]);
    assert_eq!(page.total, Some(3));
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn period_number_currency_and_uri_parameters() {
    let map = sampled(
        "fm_sem_other",
        &["Encounter", "RiskAssessment", "Invoice", "ValueSet"],
    );
    let Some(s) = installed(&map).await else {
        return;
    };
    for (id, period) in [
        ("e1", json!({"start": "2020-01-01", "end": "2020-01-10"})),
        ("e2", json!({"start": "2020-02-01", "end": "2020-02-10"})),
        ("e3", json!({"start": "2020-03-01"})),
    ] {
        put(
            &s,
            json!({"resourceType": "Encounter", "id": id, "status": "completed",
            "actualPeriod": period}),
        )
        .await;
    }
    // A period is a range: eq is overlap, and an open end never ends.
    for (q, want) in [
        ("2020-02-05", &["e2"][..]),
        ("ne2020-02-05", &["e1", "e3"]),
        ("2020-04-01", &["e3"]),
        ("lt2020-02-05", &["e1", "e2"]),
        ("eb2020-02-05", &["e1"]),
        ("gt2020-02-05", &["e2", "e3"]),
        ("sa2020-02-05", &["e3"]),
        ("ge2020-02-05", &["e2", "e3"]),
        ("le2020-02-05", &["e1", "e2"]),
    ] {
        assert_eq!(ids(&s, "Encounter", &[("date", q)]).await, want, "{q}");
    }

    for (id, p) in [("r1", "0.25"), ("r2", "0.5"), ("r3", "1000")] {
        let v = serde_json::from_str(&format!(
            r#"{{"resourceType": "RiskAssessment", "id": "{id}", "status": "final",
                "subject": {{"reference": "Patient/p"}},
                "prediction": [{{"probabilityDecimal": {p}}}]}}"#
        ))
        .expect("fixture");
        put(&s, v).await;
    }
    for (q, want) in [
        ("0.5", &["r2"][..]),
        ("ne0.5", &["r1", "r3"]),
        ("gt0.3", &["r2", "r3"]),
        ("le0.25", &["r1"]),
        ("lt100", &["r1", "r2"]),
        ("1e3", &["r3"]),
        ("gt2.5e1", &["r3"]),
        // Beyond DECIMAL(65,30): compared as DOUBLE, not truncated to 1.
        ("lt1e40", &["r1", "r2", "r3"]),
        ("gt1e40", &[]),
    ] {
        assert_eq!(
            ids(&s, "RiskAssessment", &[("probability", q)]).await,
            want,
            "{q}"
        );
    }
    refused(
        &s,
        "RiskAssessment",
        &[("probability", "likely")],
        "invalid number",
    )
    .await;

    for (id, cur) in [("i1", "USD"), ("i2", "EUR")] {
        put(
            &s,
            json!({"resourceType": "Invoice", "id": id, "status": "issued",
            "totalGross": {"value": 10, "currency": cur}}),
        )
        .await;
    }
    assert_eq!(
        ids(&s, "Invoice", &[("totalgross", "10")]).await,
        ["i1", "i2"]
    );
    assert_eq!(
        ids(&s, "Invoice", &[("totalgross", "10||EUR")]).await,
        ["i2"]
    );
    // Money has no system column; naming the currency system still matches.
    assert_eq!(
        ids(
            &s,
            "Invoice",
            &[("totalgross", "10|urn:iso:std:iso:4217|USD")]
        )
        .await,
        ["i1"]
    );

    for (id, url) in [
        ("v1", "http://x.example/vs"),
        ("v2", "http://x.example/vs/2"),
    ] {
        put(
            &s,
            json!({"resourceType": "ValueSet", "id": id, "status": "active",
            "url": url}),
        )
        .await;
    }
    // A URI matches whole unless `:below` is specified; `:below` is path-aware and case-sensitive.
    assert_eq!(
        ids(&s, "ValueSet", &[("url", "http://x.example/vs")]).await,
        ["v1"]
    );
    assert_eq!(
        ids(&s, "ValueSet", &[("url:below", "http://x.example/vs")]).await,
        ["v1", "v2"]
    );
    assert_eq!(
        ids(&s, "ValueSet", &[("url:below", "http://x.example/v")]).await,
        NONE
    );
    assert_eq!(
        ids(&s, "ValueSet", &[("url:below", "HTTP://X.EXAMPLE/VS")]).await,
        NONE
    );
    assert_eq!(sorted(&s, "ValueSet", by("url", true)).await, ["v2", "v1"]);
    refused(
        &s,
        "ValueSet",
        &[("url:above", "http://x")],
        "unsupported modifier",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

// -------------------------------------------------------- fixed defects (guards)

/// `M3.6b`/`M14.7`: FHIR data columns are plain `TEXT` and take the server's
/// case- and accent-insensitive collation, so equality must compare bytes too.
#[tokio::test]
async fn collation_string_exact_is_literal() {
    let Some((_, s)) = people("fm_def_exact").await else {
        return;
    };
    assert_eq!(
        ids(&s, "Patient", &[("family:exact", "muller")]).await,
        NONE
    );
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn collation_token_is_case_sensitive() {
    let Some((_, s)) = people("fm_def_token").await else {
        return;
    };
    assert_eq!(
        ids(&s, "Patient", &[("identifier", "URN:MRN|123")]).await,
        NONE
    );
    assert_eq!(ids(&s, "Patient", &[("gender", "FEMALE")]).await, NONE);
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn collation_reference_id_is_case_sensitive() {
    let Some((_, s)) = people("fm_def_ref").await else {
        return;
    };
    assert_eq!(
        ids(&s, "Observation", &[("subject", "Patient/A")]).await,
        NONE
    );
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn collation_uri_is_case_sensitive() {
    let map = sampled("fm_def_uri", &["ValueSet"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    put(
        &s,
        json!({"resourceType": "ValueSet", "id": "v1", "status": "active",
        "url": "http://x.example/vs"}),
    )
    .await;
    assert_eq!(
        ids(&s, "ValueSet", &[("url", "HTTP://X.example/VS")]).await,
        NONE
    );
    s.drop_schema().await.expect("drop");
}

/// A quantity column is lexical TEXT, where "10" < "9".
#[tokio::test]
async fn sorting_a_quantity_is_numeric() {
    let map = sampled("fm_def_sort", &["Observation"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    for (id, v) in [("nine", 9), ("ten", 10), ("hundred", 100)] {
        put(
            &s,
            json!({"resourceType": "Observation", "id": id, "status": "final",
            "code": {"text": "x"}, "valueQuantity": {"value": v}}),
        )
        .await;
    }
    assert_eq!(
        sorted(&s, "Observation", by("value-quantity", false)).await,
        ["nine", "ten", "hundred"]
    );
    s.drop_schema().await.expect("drop");
}

/// Equality on ci-collated TEXT columns, beyond the four tests above: trailing
/// space (PAD SPACE), chains, external URLs, type names and quantity units.
#[tokio::test]
async fn collation_every_other_equality_is_literal() {
    let Some((_, s)) = people("fm_def_coll_rest").await else {
        return;
    };
    let o = "Observation";
    let p = "Patient";
    for (rtype, key, value) in [
        (p, "family:exact", "Müller "),
        (p, "family:exact", "MÜLLER"),
        (p, "identifier", "123 "),
        (p, "identifier", "urn:MRN|"),
        (p, "identifier", "urn:mrn |123"),
        (o, "subject", "A"),
        (o, "subject", "patient/a"),
        (o, "subject", "Patient/a "),
        (o, "subject:Patient", "A"),
        (o, "patient", "A"),
        (o, "subject", "http://elsewhere.example/patient/9"),
        (o, "subject:Patient.family", "zzz"),
        (o, "value-quantity", "5.0||MG"),
        (o, "value-quantity", "5.0|HTTP://unitsofmeasure.org|mg"),
        (p, "_id", "A"),
    ] {
        assert_eq!(ids(&s, rtype, &[(key, value)]).await, NONE, "{key}={value}");
    }
    // The default string search stays case- and accent-insensitive.
    assert_eq!(ids(&s, p, &[("family", "MULLER")]).await, ["a"]);
    // A chain joins on the id byte for byte: `Patient/D` is not patient `d`.
    put(
        &s,
        json!({"resourceType": "Patient", "id": "e", "name": [{"family": "Eve"}]}),
    )
    .await;
    put(
        &s,
        json!({"resourceType": "Observation", "id": "o-case", "status": "final",
        "code": {"text": "x"}, "subject": {"reference": "Patient/E"}}),
    )
    .await;
    assert_eq!(ids(&s, o, &[("subject:Patient.family", "eve")]).await, NONE);
    s.drop_schema().await.expect("drop");
}

/// FHIR escapes: `\,` is a literal comma, `\\` a literal backslash.
#[tokio::test]
async fn an_escaped_comma_is_part_of_the_value() {
    let map = sampled("fm_def_escape", &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    for (id, family) in [("a", "Smith, Jr"), ("b", "Smith"), ("c", " Jr")] {
        put(
            &s,
            json!({"resourceType": "Patient", "id": id, "name": [{"family": family}],
            "gender": "male", "identifier": [{"system": "urn:x", "value": family}]}),
        )
        .await;
    }
    let p = "Patient";
    for key in ["family:exact", "family", "family:contains", "identifier"] {
        assert_eq!(ids(&s, p, &[(key, r"Smith\, Jr")]).await, ["a"], "{key}");
    }
    assert_eq!(
        ids(&s, p, &[("family:exact", r"Smith\, Jr,Smith")]).await,
        ["a", "b"]
    );
    // An escaped comma is one (here nonexistent) value, not two ids or dates.
    assert_eq!(ids(&s, p, &[("_id", r"a\,b")]).await, NONE);
    refused(
        &s,
        p,
        &[("_lastUpdated", r"gt2000\,lt2000")],
        "invalid date value",
    )
    .await;
    s.drop_schema().await.expect("drop");
}

async fn encounters(schema: &str, rows: &[(&str, serde_json::Value)]) -> Option<MariaDbStore> {
    let map = sampled(schema, &["Encounter"]);
    let s = installed(&map).await?;
    for (id, period) in rows {
        let mut e = json!({"resourceType": "Encounter", "id": id, "status": "completed"});
        if !period.is_null() {
            e["actualPeriod"] = period.clone();
        }
        put(&s, e).await;
    }
    Some(s)
}

/// An absent Period matches no prefix at all; a missing start is the infinite
/// past and a missing end the infinite future.
#[tokio::test]
async fn open_and_absent_periods_obey_every_prefix() {
    let Some(s) = encounters(
        "fm_def_open",
        &[
            ("none", serde_json::Value::Null),
            ("nostart-old", json!({"end": "2010-01-01"})),
            ("nostart-new", json!({"end": "2030-01-01"})),
            ("noend-old", json!({"start": "2010-01-01"})),
            ("noend-new", json!({"start": "2030-01-01"})),
        ],
    )
    .await
    else {
        return;
    };
    for (q, want) in [
        ("2020-06-15", &["noend-old", "nostart-new"][..]),
        ("eq2020-06-15", &["noend-old", "nostart-new"]),
        ("ne2020-06-15", &["noend-new", "nostart-old"]),
        ("gt2020-06-15", &["noend-new", "noend-old", "nostart-new"]),
        ("ge2020-06-15", &["noend-new", "noend-old", "nostart-new"]),
        ("lt2020-06-15", &["noend-old", "nostart-new", "nostart-old"]),
        ("le2020-06-15", &["noend-old", "nostart-new", "nostart-old"]),
        ("sa2020-06-15", &["noend-new"]),
        ("eb2020-06-15", &["nostart-old"]),
    ] {
        assert_eq!(ids(&s, "Encounter", &[("date", q)]).await, want, "{q}");
    }
    s.drop_schema().await.expect("drop");
}

/// A partial `Period.end` covers its whole year, month or day.
#[tokio::test]
async fn a_partial_period_end_covers_its_whole_precision() {
    let Some(s) = encounters(
        "fm_def_partial",
        &[
            ("day", json!({"start": "2018-01", "end": "2018-02-15"})),
            ("month", json!({"start": "2018-01", "end": "2018-02"})),
            ("year", json!({"start": "2018-01", "end": "2018"})),
            ("max", json!({"start": "2018-01", "end": "9999-12-31"})),
        ],
    )
    .await
    else {
        return;
    };
    let all = &["day", "max", "month", "year"][..];
    for (q, want) in [
        ("2018-02-15", all),
        ("ge2018-02-15", all),
        ("2018-02-28", &["max", "month", "year"][..]),
        ("gt2018-02-27", &["max", "month", "year"]),
        ("2018-03-01", &["max", "year"]),
        ("2018-12-31", &["max", "year"]),
        ("2019-01-01", &["max"]),
        ("eb2018-02-16", &["day"]),
        ("eb2018-03-01", &["day", "month"]),
        ("eb2018-02-28", &["day"]),
        ("eb2019-01-01", &["day", "month", "year"]),
        ("ne2018-02-28", &["day"]),
        ("ge9999-12-31", &["max"]),
    ] {
        assert_eq!(ids(&s, "Encounter", &[("date", q)]).await, want, "{q}");
    }
    s.drop_schema().await.expect("drop");
}

#[tokio::test]
async fn a_money_search_honours_its_system_and_code() {
    let map = sampled("fm_money", &["Invoice"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    for invoice in ["usd", "eur"].map(|id| {
        json!({"resourceType": "Invoice", "id": id, "status": "issued",
               "totalGross": {"value": 100, "currency": id.to_uppercase()}})
    }) {
        put(&store, invoice).await;
    }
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
        let got = ids(&store, "Invoice", &[("totalgross", query)]).await;
        assert_eq!(got, want, "totalgross={query}");
    }
}

/// P6.3b: a search needing more bound values than the engine takes is refused,
/// naming the limit; one within it is served.
#[tokio::test]
async fn a_search_too_big_for_the_engine_is_refused() {
    let map = sampled("fm_bindlimit", &["Patient"]);
    let Some(store) = installed(&map).await else {
        return;
    };
    put(&store, json!({"resourceType": "Patient", "id": "a"})).await;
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
    let map = sampled("fm_partial_point", &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    for (id, born) in [
        ("y", "2018"),
        ("m", "2018-06"),
        ("d", "2018-06-15"),
        ("n", "2019-01-01"),
    ] {
        put(
            &s,
            json!({"resourceType": "Patient", "id": id, "birthDate": born,
                    "deceasedDateTime": born}),
        )
        .await;
    }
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
            let mut found = ids(&s, "Patient", &[(name, q)]).await;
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
            let mut found = ids(&s, "Patient", &[(name, q)]).await;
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
    let map = sampled("fm_sem_l15a", &["Patient"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    for (id, family) in cases_seed {
        put(
            &s,
            json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}),
        )
        .await;
    }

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
        let mut found = ids(&s, "Patient", &[(param, query)]).await;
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
    let map = sampled("fm_sem_p62g", &["Patient", "Observation"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    let patient = |id: &str, system: &str, value: &str, family: &str| {
        json!({
            "resourceType": "Patient",
            "id": id,
            "identifier": [{"system": system, "value": value}],
            "name": [{"family": family}]
        })
    };
    for doc in [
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
    ] {
        put(&s, doc).await;
    }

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
        let mut found = ids(&s, rtype, &[(param, query)]).await;
        found.sort();
        assert_eq!(found, want, "{rtype}?{param}={query}");
    }
    s.drop_schema().await.expect("drop");
}

/// The last year a date can hold ends like any other, for a single date and for
/// a Period, at every precision (`P6.2`).
#[tokio::test]
async fn dates_in_the_year_9999_are_found() {
    let map = sampled("fm_sem_9999", &["Patient", "Encounter"]);
    let Some(s) = installed(&map).await else {
        return;
    };
    for (id, date) in [
        ("day", "9999-12-31"),
        ("month", "9999-12"),
        ("now", "1990-05-05"),
        ("year", "9999"),
    ] {
        put(
            &s,
            json!({"resourceType": "Patient", "id": id, "birthDate": date}),
        )
        .await;
        let end = if id == "now" { "2020-02-01" } else { date };
        put(
            &s,
            json!({"resourceType": "Encounter", "id": id, "status": "completed",
                   "actualPeriod": {"start": "2020-01-01", "end": end}}),
        )
        .await;
    }
    let births: &[(&str, &str, &[&str])] = &[
        ("birthdate", "ge2020", &["day", "month", "year"]),
        ("birthdate", "ge9999-12-31", &["day", "month", "year"]),
        ("birthdate", "gt2020", &["day", "month", "year"]),
        ("birthdate", "gt9999-12-30", &["day", "month", "year"]),
        ("birthdate", "gt9999-12-31", &[]),
        (
            "birthdate",
            "le9999-12-31",
            &["day", "month", "now", "year"],
        ),
        ("birthdate", "le9999-06", &["now", "year"]),
        ("birthdate", "lt9999-12-31", &["month", "now", "year"]),
        ("birthdate", "lt2020", &["now"]),
        ("birthdate", "9999", &["day", "month", "year"]),
        ("birthdate", "9999-12", &["day", "month"]),
        ("birthdate", "9999-12-31", &["day"]),
        ("birthdate", "9999-12-01", &[]),
        ("birthdate", "ne9999-12", &["now", "year"]),
        ("birthdate", "sa2020", &["day", "month", "year"]),
        ("birthdate", "sa9999-06", &["day", "month"]),
        ("birthdate", "sa9999", &[]),
        ("birthdate", "eb9999", &["now"]),
        ("birthdate", "eb9999-12-31", &["now"]),
        ("birthdate", "eb1990", &[]),
    ];
    let stays: &[(&str, &str, &[&str])] = &[
        ("date", "ge9999-12-31", &["day", "month", "year"]),
        ("date", "gt2020-06", &["day", "month", "year"]),
        ("date", "gt9999-12-31", &[]),
        ("date", "le2020-01-01", &["day", "month", "now", "year"]),
        ("date", "lt2020", &[]),
        ("date", "9999-12-31", &["day", "month", "year"]),
        ("date", "sa2019", &["day", "month", "now", "year"]),
        ("date", "eb9999-12-31", &["now"]),
    ];
    for (rtype, cases) in [("Patient", births), ("Encounter", stays)] {
        for (name, value, want) in cases {
            let got = ids(&s, rtype, &[(name, value)]).await;
            assert_eq!(got, *want, "{rtype} {name}={value}");
        }
    }
    s.drop_schema().await.expect("drop");
}
