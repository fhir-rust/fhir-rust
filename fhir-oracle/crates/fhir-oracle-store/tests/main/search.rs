//! Search semantics against a live server (`T11.2`): which resources each
//! query returns, and which queries are refused rather than answered.

use fhir_oracle_map::model::{ColTy, RelMap, TargetKind};
use fhir_oracle_store::StoreError;
use fhir_oracle_store::oracle::OracleStore;
use fhir_oracle_store::oracle_search::{SortKey, build_search_sql};
use serde_json::json;

use crate::live::{connect, ids, installed, params, put, refusal, sampled};

const PEOPLE: &[&str] = &["Patient", "Organization", "Practitioner", "Medication"];

/// Three patients that differ in every searched element, plus the
/// organizations and the practitioner they point at.
async fn people() -> Option<OracleStore> {
    let store = installed(PEOPLE).await?;
    for r in [
        json!({"resourceType": "Organization", "id": "org1", "name": "Acme"}),
        json!({"resourceType": "Organization", "id": "org2", "name": "Beta"}),
        json!({"resourceType": "Practitioner", "id": "dr1", "name": [{"family": "House"}]}),
        json!({"resourceType": "Patient", "id": "ann", "active": true, "gender": "female",
               "birthDate": "1974-12-25",
               "name": [{"family": "Ærø", "given": ["Anna"]}],
               "address": [{"city": "São Paulo"}],
               "identifier": [{"system": "urn:mrn", "value": "1"}],
               "managingOrganization": {"reference": "Organization/org1"},
               "generalPractitioner": [{"reference": "Practitioner/dr1"}]}),
        json!({"resourceType": "Patient", "id": "bob", "active": false, "gender": "male",
               "birthDate": "1980-01-15",
               "name": [{"family": "Brown", "given": ["Robert"]}],
               "identifier": [{"system": "urn:other", "value": "1"}, {"value": "bare"}],
               "managingOrganization": {"reference": "Organization/org2"},
               "generalPractitioner": [{"reference": "Organization/org1"}]}),
        json!({"resourceType": "Patient", "id": "cat",
               "name": [{"family": "Per_%cent"}],
               "managingOrganization": {"reference": "http://ext.example/Organization/9"}}),
    ] {
        put(&store, &r).await;
    }
    Some(store)
}

/// `(parameter, value, expected ids)`, all run so one failure names itself.
async fn expect(store: &OracleStore, rtype: &str, cases: &[(&str, &str, &[&str])]) {
    let mut wrong = Vec::new();
    for (name, value, want) in cases {
        let got = ids(store, rtype, &[(name, value)]).await;
        if got != *want {
            wrong.push(format!("{name}={value}: want {want:?}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{rtype}:\n{}", wrong.join("\n"));
}

#[tokio::test]
async fn string_token_date_and_id_parameters_select_the_right_patients() {
    let Some(store) = people().await else { return };
    expect(
        &store,
        "Patient",
        &[
            // Strings: folded prefix by default, byte-exact on :exact.
            ("family", "aer", &["ann"]),
            ("family:text", "BRO", &["bob"]),
            ("family", "rown", &[]),
            ("family:contains", "RO", &["ann", "bob"]),
            // LIKE metacharacters are literals, not wildcards.
            ("family:contains", "_%c", &["cat"]),
            ("family:contains", "%", &["cat"]),
            ("family:exact", "Ærø", &["ann"]),
            ("family:exact", "aero", &[]),
            ("family", "brown,per", &["bob", "cat"]),
            ("name", "anna", &["ann"]),
            ("address-city", "sao", &["ann"]),
            // Tokens.
            ("gender", "female", &["ann"]),
            ("gender", "female,male", &["ann", "bob"]),
            ("gender", "|female", &["ann"]),
            ("gender", "urn:x|female", &[]),
            ("active", "true", &["ann"]),
            ("active", "false", &["bob"]),
            // Not a boolean: matches nothing, in particular not `false`.
            ("active", "yes", &[]),
            ("active", "|false", &["bob"]),
            ("identifier", "1", &["ann", "bob"]),
            ("identifier", "urn:mrn|1", &["ann"]),
            ("identifier", "|bare", &["bob"]),
            ("identifier", "|1", &[]),
            ("identifier", "urn:other|", &["bob"]),
            ("identifier", "urn:mrn|2", &[]),
            // Dates: a patient without a birthDate never matches.
            ("birthdate", "1974", &["ann"]),
            ("birthdate", "eq1974-12", &["ann"]),
            ("birthdate", "ne1974-12-25", &["bob"]),
            ("birthdate", "lt1980-01-15", &["ann"]),
            ("birthdate", "le1980-01-15", &["ann", "bob"]),
            ("birthdate", "gt1974-12-25", &["bob"]),
            ("birthdate", "ge1974-12-25", &["ann", "bob"]),
            ("birthdate", "sa1974", &["bob"]),
            ("birthdate", "eb1980", &["ann"]),
            ("birthdate", "1974,1980", &["ann", "bob"]),
            // Result parameters.
            ("_id", "cat,ann", &["ann", "cat"]),
            ("_lastUpdated", "ge2000", &["ann", "bob", "cat"]),
            ("_lastUpdated", "lt2000", &[]),
        ],
    )
    .await;
    assert_eq!(
        ids(
            &store,
            "Patient",
            &[("family", "brown"), ("gender", "female")]
        )
        .await,
        Vec::<String>::new(),
        "two parameters are a conjunction"
    );
}

#[tokio::test]
async fn references_and_one_hop_chains_honour_target_types() {
    let Some(store) = people().await else { return };
    let cases: &[(&str, &str, &[&str])] = &[
        ("organization", "Organization/org1", &["ann"]),
        ("organization", "org1", &["ann"]),
        ("organization:Organization", "org2", &["bob"]),
        ("organization", "Patient/org1", &[]),
        (
            "organization",
            "http://ext.example/Organization/9",
            &["cat"],
        ),
        // A reference held in a child table.
        ("general-practitioner", "Practitioner/dr1", &["ann"]),
        ("general-practitioner", "org1", &["bob"]),
        ("general-practitioner:Practitioner", "org1", &[]),
        // Chains, from a base column and from a child table.
        ("organization:Organization.name", "acme", &["ann"]),
        (
            "organization:Organization.name",
            "acme,beta",
            &["ann", "bob"],
        ),
        (
            "general-practitioner:Practitioner.family",
            "house",
            &["ann"],
        ),
        ("general-practitioner:Organization.name", "acme", &["bob"]),
        ("general-practitioner:Practitioner.family", "nobody", &[]),
        // A type the reference can never point at matches nothing.
        ("general-practitioner:Patient.family", "brown", &[]),
    ];
    expect(&store, "Patient", cases).await;

    // The same questions on a map with no digest adjuncts on reference
    // columns: the CLOB comparison must give the same answers.
    let mut plain = sampled(PEOPLE);
    for rm in plain.resources.values_mut() {
        for t in &mut rm.tables {
            for a in &mut t.adjunct_cols {
                if a.source.contains("ref_") {
                    a.digest = None;
                }
            }
        }
    }
    let plain_store = connect(plain.clone()).await.expect("creds");
    expect(&plain_store, "Patient", cases).await;

    // And with a reference parameter that names no target types at all.
    for def in &mut plain.resources.get_mut("Patient").expect("Patient").search {
        for t in &mut def.targets {
            if let TargetKind::Reference { types, .. } = &mut t.kind {
                types.clear();
            }
        }
    }
    let untyped = connect(plain).await.expect("creds");
    expect(&untyped, "Patient", &[("organization", "org2", &["bob"])]).await;
}

#[tokio::test]
async fn sorting_paging_totals_and_cursors() {
    let Some(store) = people().await else { return };
    let page = async |query: &[(&str, &str)],
                      count: i64,
                      offset: i64,
                      sort: &[(&str, bool)],
                      after: Option<&str>| {
        let sort: Vec<SortKey> = sort
            .iter()
            .map(|(code, descending)| SortKey {
                code: (*code).to_string(),
                descending: *descending,
            })
            .collect();
        store
            .search_page("Patient", &params(query), count, offset, &sort, true, after)
            .await
            .unwrap_or_else(|e| panic!("{query:?} {sort:?}: {e}"))
    };
    // Missing values sort last in both directions.
    let up = page(&[], 10, 0, &[("birthdate", false)], None).await;
    assert_eq!(up.ids, ["ann", "bob", "cat"]);
    let down = page(&[], 10, 0, &[("birthdate", true)], None).await;
    assert_eq!(down.ids, ["bob", "ann", "cat"]);
    let by_id = page(&[], 10, 0, &[("_id", true)], None).await;
    assert_eq!(by_id.ids, ["cat", "bob", "ann"]);
    let by_time = page(&[], 10, 0, &[("_lastUpdated", true)], None).await;
    assert_eq!(by_time.ids, ["cat", "bob", "ann"], "newest first");

    let second = page(&[], 1, 1, &[], None).await;
    assert_eq!(second.ids, ["bob"]);
    assert_eq!(second.total, Some(3), "total ignores paging");

    let after = page(&[], 10, 0, &[], Some("ann")).await;
    assert_eq!(after.ids, ["bob", "cat"]);
    assert_eq!(after.total, Some(3), "total ignores the cursor");
    let filtered = page(&[("_id", "ann,cat")], 10, 0, &[], Some("ann")).await;
    assert_eq!(filtered.ids, ["cat"]);
    assert_eq!(filtered.total, Some(2));

    let without = store
        .search_full("Patient", &[], 2, 0, &[], false)
        .await
        .expect("no total");
    assert_eq!(without.ids, ["ann", "bob"]);
    assert_eq!(without.total, None);

    for (code, why) in [
        ("bogus", "unsupported sort parameter"),
        ("family", "not a base-table parameter"),
        // A CLOB column cannot be ordered here: refused, not an internal error.
        ("gender", "cannot sort by \"gender\": not supported"),
    ] {
        let sort = [SortKey {
            code: code.into(),
            descending: false,
        }];
        let err = store
            .search_full("Patient", &[], 10, 0, &sort, false)
            .await
            .expect_err(code);
        assert!(
            matches!(&err, StoreError::Unsupported(m) if m.contains(why)),
            "{code}: {err}"
        );
    }
}

#[tokio::test]
async fn queries_that_cannot_be_answered_are_refused_by_name() {
    let Some(store) = people().await else { return };
    for (name, value, why) in [
        ("bogus", "1", "unsupported search parameter \"bogus\""),
        ("_id:exact", "ann", "unsupported modifier or chain"),
        (
            "_lastUpdated:missing",
            "true",
            "unsupported modifier or chain",
        ),
        // Dropping `:not` would return the opposite set.
        ("gender:not", "female", "unsupported modifier :not"),
        ("birthdate:missing", "true", "unsupported modifier :missing"),
        ("family:missing", "true", "unsupported modifier :missing"),
        (
            "organization:not",
            "org1",
            "unsupported search modifier :not",
        ),
        ("birthdate", "yesterday", "invalid date value"),
        ("birthdate", "ap1974", "unsupported date prefix"),
        ("organization.name", "acme", "needs an explicit type"),
        (
            "bogus:Organization.name",
            "acme",
            "unsupported search parameter \"bogus\"",
        ),
        (
            "organization:Nope.name",
            "acme",
            "unknown chain target type",
        ),
        (
            "family:Organization.name",
            "acme",
            "is not a reference parameter",
        ),
        (
            "organization:Organization.partof:Organization.name",
            "acme",
            "deeper than one hop",
        ),
    ] {
        let got = refusal(&store, "Patient", &[(name, value)]).await;
        assert!(got.contains(why), "{name}={value}: {got}");
    }
    let got = refusal(&store, "Medication", &[("form", "tablet")]).await;
    assert!(got.contains("\"form\" is not supported"), "{got}");
    let got = refusal(&store, "Observation", &[]).await;
    assert_eq!(got, "unknown resource type");
}

async fn observations() -> Option<OracleStore> {
    let store = installed(&["Observation", "Patient"]).await?;
    let ucum = "http://unitsofmeasure.org";
    for r in [
        json!({"resourceType": "Patient", "id": "bob", "name": [{"family": "Brown"}]}),
        json!({"resourceType": "Observation", "id": "o1", "status": "final", "code": {"text": "a"},
               "subject": {"reference": "Patient/ann"},
               "effectiveDateTime": "2020-05-10T12:00:00Z",
               "valueQuantity": {"value": 5.4, "system": ucum, "code": "mg"}}),
        json!({"resourceType": "Observation", "id": "o2", "status": "amended", "code": {"text": "b"},
               "subject": {"reference": "Group/g1"},
               "effectivePeriod": {"start": "2021-01-01T00:00:00Z", "end": "2021-01-31T00:00:00Z"},
               "valueQuantity": {"value": 7, "system": ucum, "code": "g"}}),
        json!({"resourceType": "Observation", "id": "o3", "status": "final", "code": {"text": "c"},
               "subject": {"reference": "Patient/bob"},
               "effectivePeriod": {"start": "2022-03-01T00:00:00Z"},
               "component": [{"code": {"text": "sys"},
                              "valueQuantity": {"value": 120, "code": "mm[Hg]"}}]}),
    ] {
        put(&store, &r).await;
    }
    Some(store)
}

#[tokio::test]
async fn quantities_periods_and_subjects() {
    let Some(store) = observations().await else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("status", "final", &["o1", "o3"]),
            ("patient", "ann", &["o1"]),
            ("subject", "g1", &["o2"]),
            // `patient` is restricted to Patient targets.
            ("patient", "g1", &[]),
            ("subject:Patient.family", "brown", &["o3"]),
            ("value-quantity", "5.4", &["o1"]),
            ("value-quantity", "gt6", &["o2"]),
            ("value-quantity", "le5.4", &["o1"]),
            (
                "value-quantity",
                "5.4|http://unitsofmeasure.org|mg",
                &["o1"],
            ),
            ("value-quantity", "5.4|http://other.example|mg", &[]),
            ("value-quantity", "5.4||mg", &["o1"]),
            ("value-quantity", "5.4||g", &[]),
            ("value-quantity", "5.4|http://unitsofmeasure.org", &["o1"]),
            ("component-value-quantity", "120", &["o3"]),
            ("component-value-quantity", "120||mm[Hg]", &["o3"]),
            ("date", "2020", &["o1"]),
            ("date", "2021-01", &["o2"]),
            ("date", "ne2020", &["o2", "o3"]),
            ("date", "lt2021", &["o1"]),
            ("date", "le2020-05-10", &["o1"]),
            ("date", "sa2021", &["o3"]),
            ("date", "eb2022", &["o1", "o2"]),
            // o2 starts before this day but does not end before it.
            ("date", "eb2021-01-15", &["o1"]),
        ],
    )
    .await;
    expect(
        &store,
        "Observation",
        &[
            ("date", "gt2021-01-15", &["o2", "o3"]),
            ("date", "ge2021-01-15", &["o2", "o3"]),
        ],
    )
    .await;
    let got = refusal(&store, "Observation", &[("value-quantity", "much")]).await;
    assert!(got.contains("invalid number"), "{got}");
}

/// A missing end is open, but only on a period that exists: o1 has none.
#[tokio::test]
async fn a_period_bound_does_not_match_resources_without_a_period() {
    let Some(store) = observations().await else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[("date", "gt2030", &["o3"]), ("date", "ge2030", &["o3"])],
    )
    .await;
}

/// A Period with only an end reaches back indefinitely.
#[tokio::test]
async fn a_period_open_at_the_start_is_before_any_bound() {
    let Some(store) = installed(&["Observation"]).await else {
        return;
    };
    put(
        &store,
        &json!({"resourceType": "Observation", "id": "open", "status": "final",
                "code": {"text": "a"},
                "effectivePeriod": {"end": "2019-06-01T00:00:00Z"}}),
    )
    .await;
    expect(
        &store,
        "Observation",
        &[("date", "lt2020", &["open"]), ("date", "le2020", &["open"])],
    )
    .await;
}

async fn periods(ends: &[(&str, serde_json::Value)]) -> Option<OracleStore> {
    let store = installed(&["Observation"]).await?;
    for (id, period) in ends {
        let mut r = json!({"resourceType": "Observation", "id": id, "status": "final",
                           "code": {"text": "a"}});
        if !period.is_null() {
            r["effectivePeriod"] = period.clone();
        }
        put(&store, &r).await;
    }
    Some(store)
}

/// Every prefix against an absent value, a period open at either end, and a
/// closed one. The absent value matches none of them, `ne` included.
#[tokio::test]
async fn open_and_absent_periods_under_every_prefix() {
    let Some(store) = periods(&[
        (
            "closed",
            json!({"start": "2019-01-01", "end": "2019-12-31"}),
        ),
        ("none", serde_json::Value::Null),
        ("noend", json!({"start": "2021-06-01"})),
        ("nostart", json!({"end": "2017-06-01"})),
    ])
    .await
    else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("date", "eq2019", &["closed"]),
            ("date", "eq2016", &["nostart"]),
            ("date", "eq2030", &["noend"]),
            ("date", "ne2019", &["noend", "nostart"]),
            ("date", "ne2016", &["closed", "noend"]),
            ("date", "ne2030", &["closed", "nostart"]),
            ("date", "lt2018", &["nostart"]),
            ("date", "le2019-01-01", &["closed", "nostart"]),
            ("date", "gt2019-06-01", &["closed", "noend"]),
            ("date", "ge2030", &["noend"]),
            ("date", "gt2016", &["closed", "noend", "nostart"]),
            ("date", "sa2018", &["closed", "noend"]),
            ("date", "eb2018", &["nostart"]),
        ],
    )
    .await;
}

/// A partial `Period.end` covers its whole year, month or day.
#[tokio::test]
async fn a_partial_period_end_covers_its_whole_precision() {
    let Some(store) = periods(&[
        ("day", json!({"start": "2018-01", "end": "2018-02-15"})),
        ("month", json!({"start": "2018-01", "end": "2018-02"})),
        ("year", json!({"start": "2017", "end": "2018"})),
        ("y9999", json!({"start": "9999", "end": "9999"})),
    ])
    .await
    else {
        return;
    };
    expect(
        &store,
        "Observation",
        &[
            ("date", "2018-02-15T12:00:00Z", &["day", "month", "year"]),
            ("date", "2018-02-20", &["month", "year"]),
            ("date", "2018-12-31", &["year"]),
            ("date", "ge2018-02-28", &["month", "y9999", "year"]),
            ("date", "gt2018-03", &["y9999", "year"]),
            ("date", "eb2018-03", &["day", "month"]),
            ("date", "eb2019", &["day", "month", "year"]),
            ("date", "ne2018-02-20", &["day", "y9999"]),
        ],
    )
    .await;
}

/// `\,` is a literal comma, not an OR separator (FHIR search escaping).
#[tokio::test]
async fn an_escaped_comma_is_part_of_the_value() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    for (id, family) in [("jr", "Smith, Jr"), ("smith", "Smith")] {
        put(
            &store,
            &json!({"resourceType": "Patient", "id": id, "name": [{"family": family}],
                    "identifier": [{"value": family}]}),
        )
        .await;
    }
    expect(
        &store,
        "Patient",
        &[
            ("family:exact", r"Smith\, Jr", &["jr"]),
            ("family", r"smith\, j", &["jr"]),
            ("family:contains", r"h\, J", &["jr"]),
            ("identifier", r"Smith\, Jr", &["jr"]),
            ("family:exact", r"Smith\, Jr,Smith", &["jr", "smith"]),
            ("_id", r"jr\,smith", &[]),
        ],
    )
    .await;
}

/// Equality on ids, tokens, uris and `:exact` is case-sensitive.
#[tokio::test]
async fn equality_is_case_and_accent_sensitive() {
    let Some(store) = installed(&["Observation", "Patient"]).await else {
        return;
    };
    put(
        &store,
        &json!({"resourceType": "Patient", "id": "a", "name": [{"family": "Zoë"}],
                "identifier": [{"system": "urn:s", "value": "Ab"}]}),
    )
    .await;
    put(
        &store,
        &json!({"resourceType": "Observation", "id": "o", "status": "final",
                "code": {"text": "a"}, "subject": {"reference": "Patient/a"}}),
    )
    .await;
    expect(
        &store,
        "Patient",
        &[
            ("_id", "A", &[]),
            ("identifier", "ab", &[]),
            ("identifier", "URN:S|Ab", &[]),
            ("family:exact", "zoë", &[]),
            ("family:exact", "Zoe", &[]),
            ("family", "zoe", &["a"]),
        ],
    )
    .await;
    expect(
        &store,
        "Observation",
        &[
            ("subject", "Patient/A", &[]),
            ("subject", "A", &[]),
            ("patient", "A", &[]),
            ("subject", "Patient/a", &["o"]),
        ],
    )
    .await;
}

/// Quantities are stored as text; sorting them must still be numeric.
#[tokio::test]
async fn a_quantity_sorts_by_number_not_by_text() {
    let Some(store) = installed(&["Observation"]).await else {
        return;
    };
    for (id, v) in [("ten", 10.0), ("nine", 9.0), ("neg", -1.5), ("big", 100.0)] {
        put(
            &store,
            &json!({"resourceType": "Observation", "id": id, "status": "final",
                    "code": {"text": "a"}, "valueQuantity": {"value": v}}),
        )
        .await;
    }
    for (descending, want) in [
        (false, ["neg", "nine", "ten", "big"]),
        (true, ["big", "ten", "nine", "neg"]),
    ] {
        let sort = [SortKey {
            code: "value-quantity".into(),
            descending,
        }];
        let got = store
            .search_full("Observation", &[], 10, 0, &sort, false)
            .await
            .expect("sort");
        assert_eq!(got.ids, want, "descending={descending}");
    }
}

#[tokio::test]
async fn numbers_compare_numerically_with_fhir_precision() {
    let Some(store) = installed(&["RiskAssessment"]).await else {
        return;
    };
    for (id, p) in [("low", 0.25), ("high", 0.8)] {
        put(
            &store,
            &json!({"resourceType": "RiskAssessment", "id": id, "status": "final",
                    "subject": {"reference": "Patient/p"},
                    "prediction": [{"probabilityDecimal": p}]}),
        )
        .await;
    }
    expect(
        &store,
        "RiskAssessment",
        &[
            ("probability", "0.25", &["low"]),
            // 0.3 stands for [0.25, 0.35).
            ("probability", "0.3", &["low"]),
            ("probability", "ne0.3", &["high"]),
            ("probability", "gt0.5", &["high"]),
            ("probability", "ge0.8", &["high"]),
            ("probability", "lt0.5", &["low"]),
            ("probability", "le0.25", &["low"]),
        ],
    )
    .await;
    let got = refusal(&store, "RiskAssessment", &[("probability", "likely")]).await;
    assert!(got.contains("invalid number"), "{got}");
}

#[tokio::test]
async fn uris_are_matched_whole_and_versions_as_tokens() {
    let Some(store) = installed(&["ValueSet"]).await else {
        return;
    };
    for (id, n, v) in [("a", 1, "1.0"), ("b", 2, "2.0")] {
        put(
            &store,
            &json!({"resourceType": "ValueSet", "id": id, "status": "active",
                    "url": format!("http://example.org/vs/{n}"), "version": v,
                    "name": format!("Set{n}"),
                    "compose": {"include": [{"system": format!("http://example.org/cs/{n}")}]},
                    "useContext": [{"code": {"code": "age"},
                                    "valueQuantity": {"value": n * 10, "code": "a"}}]}),
        )
        .await;
    }
    expect(
        &store,
        "ValueSet",
        &[
            ("url", "http://example.org/vs/1", &["a"]),
            ("url", "http://example.org/vs", &[]),
            ("url", "HTTP://EXAMPLE.ORG/VS/1", &[]),
            ("url:below", "http://example.org/vs", &["a", "b"]),
            ("url:below", "http://example.org/vs/", &["a", "b"]),
            ("url:below", "http://example.org/vs/1", &["a"]),
            ("url:below", "http://example.org/v", &[]),
            ("url:below", "HTTP://EXAMPLE.ORG/VS", &[]),
            ("reference", "http://example.org/cs/2", &["b"]),
            ("version", "2.0", &["b"]),
            ("name", "set1", &["a"]),
            ("context-quantity", "gt15", &["b"]),
            ("context-quantity", "10||a", &["a"]),
        ],
    )
    .await;
    let got = refusal(&store, "ValueSet", &[("url:above", "http://example.org")]).await;
    assert!(got.contains("unsupported modifier :above"), "{got}");
    let got = refusal(&store, "ValueSet", &[("url:below", "")]).await;
    assert!(got.contains("non-empty URI"), "{got}");
}

/// U7 / U8: a `:below` URI query narrows with `<col>_idx` and confirms against
/// the source `CLOB` via `DBMS_LOB.COMPARE`, rejecting case-fold collisions,
/// >450-char prefix collisions, and tampered `url_idx` rows while matching
/// supplementary UTF-16 characters accurately.
#[tokio::test]
async fn bounded_adjunct_collision_on_uri_below_is_rejected_by_source_clob_confirmation() {
    let Some(store) = installed(&["ValueSet"]).await else {
        return;
    };
    let shared_prefix = format!("http://example.org/{}", "a".repeat(440));
    let long_v1 = format!("{shared_prefix}/v1/leaf");
    let long_v2 = format!("{shared_prefix}/v2/leaf");
    let long_prefix_v1 = format!("{shared_prefix}/v1");
    for (id, url) in [
        ("root", "http://example.org/ValueSet"),
        ("child", "http://example.org/ValueSet/child"),
        ("sibling", "http://example.org/ValueSet2"),
        ("case-trap", "http://example.org/valueset/child"),
        ("long-1", long_v1.as_str()),
        ("long-2", long_v2.as_str()),
        ("emoji", "http://example.org/🔥/ValueSet/sub"),
    ] {
        put(
            &store,
            &json!({
                "resourceType": "ValueSet",
                "id": id,
                "status": "active",
                "url": url,
            }),
        )
        .await;
    }

    // Tamper `sibling`'s `url_idx` to match `child`'s folded prefix so `url_idx`
    // matches even though `sibling`'s source `CLOB` still holds `...ValueSet2`.
    store
        .exec_raw(
            "UPDATE \"R5\".\"value_set\" \
             SET \"url_idx\" = (SELECT \"url_idx\" FROM \"R5\".\"value_set\" WHERE \"id\" = 'child') \
             WHERE \"id\" = 'sibling'",
        )
        .await
        .expect("tamper url_idx");

    expect(
        &store,
        "ValueSet",
        &[
            (
                "url:below",
                "http://example.org/ValueSet",
                &["child", "root"],
            ),
            ("url:below", &long_prefix_v1, &["long-1"]),
            ("url:below", "http://example.org/🔥/ValueSet", &["emoji"]),
        ],
    )
    .await;

    store.drop_schema().await.expect("drop");
}

/// A map generated before folding existed has no `_norm` column: strings are
/// then matched exactly through the digest, and anything looser is refused.
#[tokio::test]
async fn strings_without_a_folded_column_match_exactly_or_refuse() {
    let Some(_) = people().await else { return };
    let mut old = sampled(PEOPLE);
    for def in &mut old.resources.get_mut("Patient").expect("Patient").search {
        for t in &mut def.targets {
            if let TargetKind::Str { norm, .. } = &mut t.kind {
                *norm = None;
            }
        }
    }
    let store = connect(old).await.expect("creds");
    expect(
        &store,
        "Patient",
        &[
            ("family", "Brown", &["bob"]),
            ("family:exact", "Brown", &["bob"]),
            ("family:text", "Brown", &["bob"]),
            ("family", "brown", &[]),
            ("family", "Bro", &[]),
        ],
    )
    .await;
    for (name, why) in [
        ("family:contains", ":contains without a folded column"),
        ("family:above", "unsupported modifier :above"),
    ] {
        let got = refusal(&store, "Patient", &[(name, "Brown")]).await;
        assert!(got.contains(why), "{name}: {got}");
    }
    let got = refusal(
        &people().await.expect("creds"),
        "Patient",
        &[("family:above", "x")],
    )
    .await;
    assert!(got.contains("unsupported modifier :above"), "{got}");
}

fn sql_for(map: &RelMap, query: &[(&str, &str)]) -> Result<String, String> {
    build_search_sql(
        map,
        &map.resources["Patient"],
        &params(query),
        10,
        0,
        &[],
        None,
    )
    .map(|q| q.sql)
    .map_err(|e| e.to_string())
}

/// No server needed: what the builder does with column shapes the shipped map
/// does not contain.
#[test]
fn the_builder_refuses_missing_digests_and_compares_bounded_columns_directly() {
    let mut bare = sampled(&["Patient"]);
    let rm = bare.resources.get_mut("Patient").expect("Patient");
    for t in &mut rm.tables {
        t.adjunct_cols.clear();
    }
    let err = sql_for(&bare, &[("family:exact", "x")]).expect_err("no digest");
    assert!(err.contains("no digest adjunct"), "{err}");
    for def in &mut bare.resources.get_mut("Patient").expect("Patient").search {
        for t in &mut def.targets {
            if let TargetKind::Str { norm, .. } = &mut t.kind {
                *norm = None;
            }
        }
    }
    let err = sql_for(&bare, &[("family", "x")]).expect_err("no digest, no norm");
    assert!(err.contains("regenerate the map"), "{err}");

    // VARCHAR2 reference columns need neither a digest nor DBMS_LOB.
    for t in &mut bare.resources.get_mut("Patient").expect("Patient").tables {
        for c in &mut t.cols {
            if c.name.contains("ref_") {
                c.ty = ColTy::TextC;
            }
        }
    }
    let sql = sql_for(&bare, &[("organization", "org1")]).expect("bare id");
    assert!(
        sql.contains("p.\"managing_organization_ref_type\" IN (:1)")
            && sql.contains("p.\"managing_organization_ref_id\" = :2"),
        "{sql}"
    );
    assert!(!sql.contains("DBMS_LOB"), "{sql}");
}

#[tokio::test]
async fn a_money_search_honours_its_system_and_code() {
    let Some(store) = installed(&["Invoice"]).await else {
        return;
    };
    for invoice in ["usd", "eur"].map(|id| {
        json!({"resourceType": "Invoice", "id": id, "status": "issued",
               "totalGross": {"value": 100, "currency": id.to_uppercase()}})
    }) {
        put(&store, &invoice).await;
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
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    put(&store, &json!({"resourceType": "Patient", "id": "a"})).await;
    let ids = |n: usize| vec![("_id".to_string(), vec!["a"; n].join(","))];
    let page = store
        .search_page("Patient", &ids(2000), 10, 0, &[], true, None)
        .await
        .expect("2000 values");
    assert_eq!((page.ids.len(), page.total), (1, Some(1)), "2000 values");
    match store
        .search_page("Patient", &ids(65536), 10, 0, &[], true, None)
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
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    for (id, d) in [
        ("y", "2018"),
        ("m", "2018-06"),
        ("d", "2018-06-15"),
        ("n", "2019-01-01"),
    ] {
        put(
            &store,
            &json!({"resourceType": "Patient", "id": id, "birthDate": d, "deceasedDateTime": d}),
        )
        .await;
    }
    // The same answers from a `date` column and from a `timestamp` one.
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
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    for (id, family) in cases_seed {
        put(
            &store,
            &json!({"resourceType": "Patient", "id": id, "name": [{"family": family}]}),
        )
        .await;
    }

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

/// `U4a` / `U6` / `U8`: a simulated SHA-256 digest collision in `_h` must
/// still be rejected by the source `CLOB` confirmation (`DBMS_LOB.COMPARE`),
/// while reconstructing `"bob"` keeps the stored source values untouched (`U3`).
#[tokio::test]
async fn digest_adjunct_collision_is_rejected_by_source_clob_confirmation() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    put(
        &store,
        &json!({
            "resourceType": "Patient",
            "id": "ann",
            "name": [{"family": "Ærø"}],
            "identifier": [{"system": "urn:s", "value": "id-ann"}]
        }),
    )
    .await;
    put(
        &store,
        &json!({
            "resourceType": "Patient",
            "id": "bob",
            "name": [{"family": "Brown"}],
            "identifier": [{"system": "urn:s", "value": "id-bob"}]
        }),
    )
    .await;

    // Overwrite bob's indexed `RAW(32)` digest adjuncts with ann's digests,
    // simulating a hash collision in `patient_name.family_h` and
    // `patient_identifier.value_h`.
    store
        .exec_raw(
            "UPDATE \"R5\".\"patient_name\" \
             SET \"family_h\" = (SELECT \"family_h\" FROM \"R5\".\"patient_name\" WHERE \"rid\" = 'ann') \
             WHERE \"rid\" = 'bob'",
        )
        .await
        .expect("collide family_h");
    store
        .exec_raw(
            "UPDATE \"R5\".\"patient_identifier\" \
             SET \"value_h\" = (SELECT \"value_h\" FROM \"R5\".\"patient_identifier\" WHERE \"rid\" = 'ann'), \
                 \"system_h\" = (SELECT \"system_h\" FROM \"R5\".\"patient_identifier\" WHERE \"rid\" = 'ann') \
             WHERE \"rid\" = 'bob'",
        )
        .await
        .expect("collide identifier digests");

    assert_eq!(
        ids(&store, "Patient", &[("family:exact", "Ærø")]).await,
        ["ann"],
        "family:exact must confirm against source CLOB, not trust _h alone"
    );
    assert_eq!(
        ids(&store, "Patient", &[("identifier", "urn:s|id-ann")]).await,
        ["ann"],
        "token lookup must confirm against source CLOB, not trust _h alone"
    );

    let bob = store
        .get("Patient", "bob")
        .await
        .expect("get bob")
        .expect("bob present");
    assert_eq!(bob["name"][0]["family"], "Brown");
    assert_eq!(bob["identifier"][0]["value"], "id-bob");

    store.drop_schema().await.expect("drop");
}

/// `P6.2g`: `\|`, `\$`, and `\\` stand for the literal character rather than
/// acting as separators or escape prefixes.
#[tokio::test]
async fn escaped_separators_are_literal() {
    let Some(store) = installed(&["Patient", "Observation"]).await else {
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
        put(&store, &doc).await;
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
        let mut found = ids(&store, rtype, &[(param, query)]).await;
        found.sort();
        assert_eq!(found, want, "{rtype}?{param}={query}");
    }
    store.drop_schema().await.expect("drop");
}

/// M14.7a: a stored number `NUMBER` cannot hold matches no search and sorts
/// last, and does not stop the others from being found.
#[tokio::test]
async fn a_stored_number_out_of_range_does_not_break_the_search() {
    let Some(store) = installed(&["Observation"]).await else {
        return;
    };
    for (id, value) in [
        ("huge", "1e400"),
        ("minus-huge", "-1e400"),
        ("nine", "9"),
        ("ten", "10"),
        ("tiny", "1e-400"),
    ] {
        let doc: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"resourceType": "Observation", "id": "{id}", "status": "final",
                "code": {{"text": "x"}},
                "valueQuantity": {{"value": {value}, "code": "mg"}}}}"#
        ))
        .expect("json");
        put(&store, &doc).await;
    }
    expect(
        &store,
        "Observation",
        &[
            ("value-quantity", "gt5", &["nine", "ten"]),
            ("value-quantity", "10||mg", &["ten"]),
            ("value-quantity", "lt10", &["nine", "tiny"]),
            ("value-quantity", "ne10", &["nine", "tiny"]),
            ("value-quantity", "lt1e125", &["nine", "ten", "tiny"]),
            ("value-quantity", "gt1e-400", &["nine", "ten"]),
        ],
    )
    .await;
    // A term the engine cannot hold is refused: it would find nothing.
    for term in ["lt1e126", "gt-1e200"] {
        let got = refusal(&store, "Observation", &[("value-quantity", term)]).await;
        assert!(got.contains("out of range"), "{got}");
    }
    let sort = [SortKey {
        code: "value-quantity".into(),
        descending: true,
    }];
    let got = store
        .search_full("Observation", &[], 10, 0, &sort, false)
        .await
        .expect("sort");
    assert_eq!(got.ids, ["ten", "nine", "tiny", "huge", "minus-huge"]);
}

/// M14.7a: a session whose locale writes decimals with a comma still reads the
/// stored ones.
#[tokio::test]
async fn numbers_are_found_under_a_comma_locale() {
    let Some(store) = installed(&["Observation"]).await else {
        return;
    };
    for (id, v) in [("low", 1.5), ("high", 2.5)] {
        put(
            &store,
            &json!({"resourceType": "Observation", "id": id, "status": "final",
                    "code": {"text": "a"}, "valueQuantity": {"value": v}}),
        )
        .await;
    }
    store
        .exec_raw(
            "CREATE OR REPLACE TRIGGER \"R5\".\"comma_locale\" AFTER LOGON ON SCHEMA \
             BEGIN EXECUTE IMMEDIATE \
             'ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '',.'''; END;",
        )
        .await
        .expect("trigger");
    let separator = crate::live::scalar("SELECT TO_CHAR(1.5) FROM DUAL");
    let german = crate::live::connect(sampled(&["Observation"]))
        .await
        .expect("credentials");
    let query = [("value-quantity".to_string(), "gt2.25".to_string())];
    let found = german.search("Observation", &query, 10, 0).await;
    let sort = [SortKey {
        code: "value-quantity".into(),
        descending: false,
    }];
    let sorted = german
        .search_full("Observation", &[], 10, 0, &sort, false)
        .await;
    store
        .exec_raw("DROP TRIGGER \"R5\".\"comma_locale\"")
        .await
        .expect("drop trigger");

    assert_eq!(separator, "1,5", "the locale was in force");
    assert_eq!(found.expect("search"), ["high"]);
    assert_eq!(sorted.expect("sort").ids, ["low", "high"]);
}

/// P6.2i (**F-211**): a birth date in the last year, month or day of 9999 is on
/// or after 2020, whatever its precision.
#[tokio::test]
async fn a_birth_date_at_the_end_of_9999_is_after_2020() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    for (id, date) in [
        ("d", "9999-12-31"),
        ("m", "9999-12"),
        ("past", "1999"),
        ("y", "9999"),
    ] {
        put(
            &store,
            &json!({"resourceType": "Patient", "id": id, "birthDate": date}),
        )
        .await;
    }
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
}

/// A search reads one snapshot, and the engine can refuse one while others write
/// (`ORA-08177`, `ORA-08176`, F-227), above all while the first rows give the
/// tables their storage. That is a reason to read again, not an answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_search_during_the_first_writes_does_not_fail() {
    for round in 0..5 {
        let Some(store) = installed(&["Patient"]).await else {
            return;
        };
        let store = std::sync::Arc::new(store);
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let store = store.clone();
                tokio::spawn(async move {
                    for n in 0..8 {
                        let body = json!({"resourceType": "Patient", "id": format!("w{w}-{n}"),
                                          "active": true, "name": [{"family": "F"}]});
                        put(&store, &body).await;
                    }
                })
            })
            .collect();
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let store = store.clone();
                tokio::spawn(async move {
                    let criteria = params(&[("family", "F")]);
                    for _ in 0..20 {
                        let found = store.search("Patient", &criteria, 5, 0);
                        found
                            .await
                            .unwrap_or_else(|e| panic!("search, round {round}: {e}"));
                        let page = store.history_page(Some("Patient"), 5, None);
                        page.await
                            .unwrap_or_else(|e| panic!("history, round {round}: {e}"));
                        let got = store.get("Patient", "w0-0");
                        got.await
                            .unwrap_or_else(|e| panic!("get, round {round}: {e}"));
                    }
                })
            })
            .collect();
        for task in writers.into_iter().chain(readers) {
            task.await.expect("task");
        }
        store.drop_schema().await.expect("drop");
    }
}
