//! Search semantics against live PostgreSQL: token, string, date (incl.
//! precision edges and Periods), reference, number, quantity, _id, and
//! unsupported-parameter behavior. Gated on FHIR_POSTGRESQL_TEST_DB.

use std::path::PathBuf;
use std::sync::Arc;

use fhir_postgresql_store::Store;
use fhir_postgresql_store::StoreError;
use serde_json::json;

use crate::common;

fn spec_defs() -> Option<PathBuf> {
    let root = std::env::var("FHIR_POSTGRESQL_SPEC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../fhir/doc/fhir-specifications"
            ))
        });
    let defs = root.join("r5").join("fhir-definitions-json");
    defs.exists().then_some(defs)
}

async fn test_store() -> Option<Store> {
    test_store_in("searchtest").await
}

/// Each test installs its own schema: two tests dropping and creating the
/// same one concurrently deadlock on the catalog locks.
async fn test_store_in(schema: &str) -> Option<Store> {
    let _db = common::test_db()?;
    let defs = spec_defs()?;
    let map = Arc::new(fhir_postgresql_gen::generate(&defs, schema).expect("generate"));
    let cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
    let store = Store::connect(cfg, map).await.expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("search-checksum").await.expect("init");
    Some(store)
}

async fn ids(store: &Store, rtype: &str, params: &[(&str, &str)]) -> Vec<String> {
    let p: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    store.search(rtype, &p, 100, 0).await.expect("search")
}

#[tokio::test]
async fn search_semantics() {
    let Some(store) = test_store().await else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return;
    };

    // Fixtures.
    store
        .put(&json!({
            "resourceType": "Patient", "id": "alice",
            "active": true, "gender": "female", "birthDate": "1980-03-15",
            "name": [{"family": "Smith", "given": ["Alice", "Beth"]}],
            "identifier": [{"system": "http://acme.org/mrn", "value": "MRN-1"}],
            "managingOrganization": {"reference": "Organization/acme"}
        }))
        .await
        .expect("alice");
    store
        .put(&json!({
            "resourceType": "Patient", "id": "bob",
            "active": false, "gender": "male", "birthDate": "1980-11",
            "name": [{"family": "Smithson"}],
            "identifier": [{"system": "http://other.org", "value": "MRN-1"}]
        }))
        .await
        .expect("bob");
    store
        .put(&json!({
            "resourceType": "Patient", "id": "carol",
            "gender": "female", "birthDate": "1994-06-01",
            "name": [{"family": "Jones", "given": ["Carol"]}]
        }))
        .await
        .expect("carol");
    store
        .put(&json!({
            "resourceType": "Observation", "id": "obs1", "status": "final",
            "code": {"coding": [{"system": "http://loinc.org", "code": "8480-6"}]},
            "subject": {"reference": "Patient/alice"},
            "effectivePeriod": {"start": "2026-01-01", "end": "2026-03-01"},
            "valueQuantity": {"value": 120.5, "system": "http://unitsofmeasure.org", "code": "mm[Hg]"}
        }))
        .await
        .expect("obs1");
    store
        .put(&json!({
            "resourceType": "Observation", "id": "obs2", "status": "preliminary",
            "code": {"coding": [{"system": "http://loinc.org", "code": "9279-1"}]},
            "subject": {"reference": "Patient/bob"},
            "effectiveDateTime": "2026-06-15T10:30:00Z",
            "valueQuantity": {"value": 16, "system": "http://unitsofmeasure.org", "code": "/min"}
        }))
        .await
        .expect("obs2");

    // Token on primitive (code + boolean).
    assert_eq!(
        ids(&store, "Patient", &[("gender", "female")]).await,
        ["alice", "carol"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("active", "true")]).await,
        ["alice"]
    );
    // Token system|value on Identifier.
    assert_eq!(
        ids(
            &store,
            "Patient",
            &[("identifier", "http://acme.org/mrn|MRN-1")]
        )
        .await,
        ["alice"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("identifier", "MRN-1")]).await,
        ["alice", "bob"]
    );
    // Token on CodeableConcept coding.
    assert_eq!(
        ids(
            &store,
            "Observation",
            &[("code", "http://loinc.org|8480-6")]
        )
        .await,
        ["obs1"]
    );
    // OR values.
    assert_eq!(
        ids(&store, "Observation", &[("code", "8480-6,9279-1")]).await,
        ["obs1", "obs2"]
    );

    // String: prefix (default), exact, contains; multi-part name.
    assert_eq!(
        ids(&store, "Patient", &[("family", "Smith")]).await,
        ["alice", "bob"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("family:exact", "Smith")]).await,
        ["alice"]
    );
    assert_eq!(ids(&store, "Patient", &[("name", "beth")]).await, ["alice"]);
    assert_eq!(
        ids(&store, "Patient", &[("name:contains", "ones")]).await,
        ["carol"]
    );

    // String search is accent-insensitive as well as case-insensitive
    // (P6.6). Every spelling below must find the same patient, including the
    // decomposed form, which an ILIKE comparison misses.
    store
        .put(&json!({
            "resourceType": "Patient", "id": "dora",
            "name": [{"family": "Müller", "given": ["Zoë"]}]
        }))
        .await
        .expect("put dora");
    for term in ["Müller", "muller", "MULLER", "Mu\u{308}ller", "mül"] {
        assert_eq!(
            ids(&store, "Patient", &[("family", term)]).await,
            ["dora"],
            "family={term:?} should match the folded column"
        );
    }
    assert_eq!(
        ids(&store, "Patient", &[("name:contains", "oe")]).await,
        ["dora"],
        ":contains folds the term and the stored value alike"
    );
    // `:exact` is defined as the literal string, so folding must not leak
    // into it: an unaccented spelling is not an exact match.
    assert_eq!(
        ids(&store, "Patient", &[("family:exact", "Müller")]).await,
        ["dora"]
    );
    assert!(
        ids(&store, "Patient", &[("family:exact", "muller")])
            .await
            .is_empty(),
        ":exact must stay literal"
    );
    // Non-Latin scripts fold too: Greek accents and case.
    store
        .put(&json!({
            "resourceType": "Patient", "id": "elena",
            "name": [{"family": "ΑΘΉΝΑ"}]
        }))
        .await
        .expect("put elena");
    assert_eq!(
        ids(&store, "Patient", &[("family", "αθην")]).await,
        ["elena"]
    );

    // Date precision: partial birthDate "1980-11" is inside 1980.
    assert_eq!(
        ids(&store, "Patient", &[("birthdate", "1980")]).await,
        ["alice", "bob"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("birthdate", "1980-03")]).await,
        ["alice"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("birthdate", "ge1980-06")]).await,
        ["bob", "carol"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("birthdate", "lt1980-06")]).await,
        ["alice"]
    );
    // AND across parameters.
    assert_eq!(
        ids(
            &store,
            "Patient",
            &[("gender", "female"), ("birthdate", "ge1990")]
        )
        .await,
        ["carol"]
    );

    // Date on choice effective[x]: Period overlap and dateTime point.
    assert_eq!(
        ids(&store, "Observation", &[("date", "2026-02")]).await,
        ["obs1"]
    );
    assert_eq!(
        ids(&store, "Observation", &[("date", "2026-06-15")]).await,
        ["obs2"]
    );
    assert_eq!(
        ids(&store, "Observation", &[("date", "ge2026-01")]).await,
        ["obs1", "obs2"]
    );

    // Reference.
    assert_eq!(
        ids(&store, "Observation", &[("subject", "Patient/alice")]).await,
        ["obs1"]
    );
    assert_eq!(
        ids(&store, "Patient", &[("organization", "Organization/acme")]).await,
        ["alice"]
    );

    // Quantity.
    assert_eq!(
        ids(
            &store,
            "Observation",
            &[("value-quantity", "120.5|http://unitsofmeasure.org|mm[Hg]")]
        )
        .await,
        ["obs1"]
    );
    assert_eq!(
        ids(&store, "Observation", &[("value-quantity", "gt100")]).await,
        ["obs1"]
    );

    // _id and paging.
    assert_eq!(
        ids(&store, "Patient", &[("_id", "bob,carol")]).await,
        ["bob", "carol"]
    );
    let page: Vec<String> = store.search("Patient", &[], 2, 1).await.expect("page");
    assert_eq!(page, ["bob", "carol"]);

    // Unsupported parameter errors (strict semantics at the store level).
    let err = store
        .search(
            "Observation",
            &[(
                "value-canonical".to_string(),
                "http://example.org".to_string(),
            )],
            10,
            0,
        )
        .await
        .expect_err("Observation.value-canonical is uncompiled");
    assert!(err.to_string().contains("not supported"), "{err}");
    let err = store
        .search("Patient", &[("nope".to_string(), "x".to_string())], 10, 0)
        .await
        .expect_err("unknown param");
    assert!(err.to_string().contains("unsupported"), "{err}");
}

/// A string prefix search must use its index in the *generic* plan (P6.6).
///
/// This is the regression that motivated the folded column. Written the
/// obvious way — `col ILIKE $1 || '%'`, or even a plain `LIKE $1` against a
/// `text_pattern_ops` index — PostgreSQL can only extract a prefix from a
/// *constant* pattern, so the generic plan scans the whole table. The fix is
/// to compute the range bounds in Rust and emit `>= AND <`, which is an
/// ordinary index condition the planner needs no pattern analysis to use.
#[tokio::test]
async fn string_prefix_search_uses_its_index() {
    let Some(store) = test_store_in("searchplan").await else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return;
    };
    let params = vec![("family".to_string(), "müll".to_string())];
    let plan = store
        .explain_generic_for_test("Patient", &params)
        .await
        .expect("explain")
        .join("\n");
    assert!(
        plan.contains("Index Scan") || plan.contains("Index Only Scan"),
        "prefix search fell back to a sequential scan under a generic plan:\n{plan}"
    );
    assert!(
        plan.contains(">=") && plan.contains('<'),
        "expected a range index condition, got:\n{plan}"
    );
}

/// The last year FHIR can write, at each precision, is later than 2020 (P6.2).
#[tokio::test]
async fn dates_in_the_year_9999_are_found() {
    let Some(store) = crate::support::fresh("cov_9999", &["Patient"]).await else {
        return;
    };
    for (id, date) in [
        ("day", "9999-12-31"),
        ("month", "9999-12"),
        ("old", "2019-12-31"),
        ("year", "9999"),
    ] {
        store
            .put(&json!({"resourceType": "Patient", "id": id, "birthDate": date}))
            .await
            .expect("put");
    }
    for (query, want) in [
        ("ge2020", &["day", "month", "year"][..]),
        ("9999", &["day", "month", "year"]),
        ("9999-12", &["day", "month"]),
        ("9999-12-31", &["day"]),
        ("lt9999", &["old"]),
    ] {
        assert_eq!(
            ids(&store, "Patient", &[("birthdate", query)]).await,
            want,
            "birthdate={query}"
        );
    }
}

#[tokio::test]
async fn a_money_search_honours_its_system_and_code() {
    let Some(store) = test_store_in("moneytest").await else {
        eprintln!("skipping: FHIR_POSTGRESQL_TEST_DB not set or spec missing");
        return;
    };
    for invoice in ["usd", "eur"].map(|id| {
        json!({"resourceType": "Invoice", "id": id, "status": "issued",
               "totalGross": {"value": 100, "currency": id.to_uppercase()}})
    }) {
        store.put(&invoice).await.expect("seed");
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
        let mut got = ids(&store, "Invoice", &[("totalgross", query)]).await;
        got.sort();
        assert_eq!(got, want, "totalgross={query}");
    }
}

/// P6.3b: a search needing more bound values than the engine takes is refused,
/// naming the limit; one within it is served.
#[tokio::test]
async fn a_search_too_big_for_the_engine_is_refused() {
    let Some(store) = test_store_in("bindlimit").await else {
        return;
    };
    store
        .put(&json!({"resourceType": "Patient", "id": "a"}))
        .await
        .expect("seed");
    let ids = |n: usize| vec![("_id".to_string(), vec!["a"; n].join(","))];
    let page = store
        .search_page("Patient", &ids(2000), 10, 0, &[], true, None)
        .await
        .expect("2000 values");
    assert_eq!((page.ids.len(), page.total), (1, Some(1)), "2000 values");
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

/// P6.2h: what a date search matches does not depend on the session's
/// `TimeZone`. A `date` column compared with a `timestamptz` bound is converted
/// in that zone, so east of UTC `birthdate=2018-06-15` missed that birth date.
#[tokio::test]
async fn date_search_does_not_depend_on_the_session_time_zone() {
    let types = &["Patient"];
    if crate::support::fresh("search_zones", types).await.is_none() {
        return;
    }
    let birth: &[(&str, usize)] = &[
        ("2018-06-15", 1),
        ("2018-06", 1),
        // A day is not inside an instant (F-119), but part of it is after one.
        ("2018-06-15T00:00:00Z", 0),
        ("2018-06-15T00:00:00", 0),
        ("ne2018-06-15", 0),
        ("lt2018-06-15", 0),
        ("le2018-06-15", 1),
        ("gt2018-06-15", 0),
        ("ge2018-06-15", 1),
        ("sa2018-06-14", 1),
        ("eb2018-06-16", 1),
        ("lt2018-06-15T00:00:00Z", 0),
        ("gt2018-06-15T00:00:00Z", 1),
    ];
    // A value written without an offset is UTC, as a stored one is.
    let death: &[(&str, usize)] = &[
        ("2018-07-01T10:00:00", 1),
        ("ge2018-07-01T10:00:00", 1),
        ("lt2018-07-01T10:00:00", 0),
        ("2018-07-01T12:00:00+02:00", 1),
    ];
    let mut wrong = Vec::new();
    for zone in ["UTC", "America/New_York", "Pacific/Kiritimati"] {
        let mut cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
        cfg.options(format!("-c timezone={zone}"));
        let map = crate::support::reduced_map("search_zones", types).expect("map");
        let store = Store::connect(cfg, Arc::new(map)).await.expect("connect");
        store
            .put(
                &json!({"resourceType": "Patient", "id": "p", "birthDate": "2018-06-15",
                         "deceasedDateTime": "2018-07-01T10:00:00Z"}),
            )
            .await
            .expect("put");
        for (name, cases) in [("birthdate", birth), ("death-date", death)] {
            for &(value, expected) in cases {
                let found = store
                    .search("Patient", &[(name.into(), value.into())], 10, 0)
                    .await
                    .expect("search")
                    .len();
                if found != expected {
                    wrong.push(format!("{zone} {name}={value}: {found}, not {expected}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// F-119: a point value with year, month or day precision covers that whole
/// span. `eq` means contained in the searched range; `gt`, `ge` and `eb`
/// use the end of the stored span. Run east of UTC, where a `date` column
/// and a `timestamptz` bound disagree about the day.
#[tokio::test]
async fn partial_precision_point_dates_cover_their_span() {
    let types = &["Patient"];
    if crate::support::fresh("search_partial_point", types)
        .await
        .is_none()
    {
        return;
    }
    let mut cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
    cfg.options("-c timezone=Pacific/Kiritimati");
    let map = crate::support::reduced_map("search_partial_point", types).expect("map");
    let store = Store::connect(cfg, Arc::new(map)).await.expect("connect");
    for (id, born) in [
        ("y", "2018"),
        ("m", "2018-06"),
        ("d", "2018-06-15"),
        ("n", "2019-01-01"),
    ] {
        store
            .put(
                &json!({"resourceType": "Patient", "id": id, "birthDate": born,
                         "deceasedDateTime": born}),
            )
            .await
            .expect("put");
    }
    for (value, want) in [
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
            let mut found = store
                .search("Patient", &[(name.into(), value.into())], 10, 0)
                .await
                .expect("search");
            found.sort();
            assert_eq!(found, want, "{name}={value}");
        }
    }
    // A search value with a time is narrower than a stored day: the day is
    // not inside it, and starts before it (audit of 2026-12-07, finding 2).
    for (value, want) in [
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
            let mut found = store
                .search("Patient", &[(name.into(), value.into())], 10, 0)
                .await
                .expect("search");
            found.sort();
            assert_eq!(found, want, "{name}={value}");
        }
    }
}

/// F-103 / L15 / L15a / L8 / L9: multilingual folding across voiced/unvoiced
/// kana (NFC vs NFD), Latin diacritics/expansions, non-Latin scripts without
/// romanisation, Turkish casing, literal `:exact` matching, and codepoint-exact
/// reconstruction.
#[tokio::test]
async fn l15a_multilingual_search_and_reconstruction() {
    let Some(store) = crate::support::fresh("search_l15a", &["Patient"]).await else {
        return;
    };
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
    for (id, family) in cases_seed {
        store
            .put(&json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}))
            .await
            .expect("seed");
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
        let mut found = store
            .search("Patient", &[(param.into(), query.into())], 100, 0)
            .await
            .expect("search");
        found.sort();
        assert_eq!(found, want, "{param}={query}");
    }
    for (id, expected_family) in cases_seed {
        let got = store
            .get("Patient", id)
            .await
            .expect("get")
            .expect("present");
        let got_family = got.resource["name"][0]["family"]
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
    let Some(store) = crate::support::fresh("search_p62g", &["Patient", "Observation"]).await
    else {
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
        store.put(&doc).await.expect("seed");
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
        let mut found = store
            .search(rtype, &[(param.into(), query.into())], 100, 0)
            .await
            .expect("search");
        found.sort();
        assert_eq!(found, want, "{rtype}?{param}={query}");
    }
    store.drop_schema().await.expect("drop");
}
