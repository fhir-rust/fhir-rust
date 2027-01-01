//! Regression tests for search and store defects found across the ports
//! (D1-D9 in the cross-port sweep): absent and open-ended Periods, escaped
//! commas, numeric sort, partial-precision `Period.end`, literal matching,
//! destructive upgrade order and version-counter exhaustion.

use std::sync::Arc;

use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::StoreError;
use fhir_sqlite_store::{Audit, sqlite::SqliteStore};
use fhir_store::search::SortKey;
use serde_json::{Value, json};

fn sampled(types: &[&str]) -> RelMap {
    let mut map = RelMap::bundled("r5").expect("bundled R5 map");
    map.resources
        .retain(|name, _| types.contains(&name.as_str()));
    assert_eq!(
        map.resources.len(),
        types.len(),
        "unknown type in {types:?}"
    );
    map
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("defect-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

async fn seeded(name: &str, types: &[&str], docs: &[Value]) -> SqliteStore {
    let db = scratch(name).join("fhir.sqlite");
    let store = SqliteStore::open(db, Arc::new(sampled(types)))
        .await
        .expect("open");
    store.init(name).await.expect("init");
    for doc in docs {
        store.put(doc, &Audit::cli()).await.expect("seed");
    }
    store
}

/// Matching ids, sorted.
async fn ids(store: &SqliteStore, rtype: &str, name: &str, value: &str) -> Vec<String> {
    let mut found = store
        .search(rtype, &[(name.to_string(), value.to_string())], 100, 0)
        .await
        .expect("search");
    found.sort();
    found
}

fn encounter(id: &str, period: Option<Value>) -> Value {
    let mut doc = json!({"resourceType": "Encounter", "id": id, "status": "completed"});
    if let Some(p) = period {
        doc["actualPeriod"] = p;
    }
    doc
}

/// D1, D2: an absent Period matches no comparison; a missing end is +infinity
/// and a missing start -infinity.
#[tokio::test]
async fn absent_and_open_periods_compare_correctly() {
    let store = seeded(
        "open-period",
        &["Encounter"],
        &[
            encounter("none", None),
            encounter(
                "closed",
                Some(json!({"start": "2018-03-01", "end": "2018-03-31"})),
            ),
            encounter("noend", Some(json!({"start": "2018-03-01"}))),
            encounter("nostart", Some(json!({"end": "2018-03-31"}))),
        ],
    )
    .await;
    for (query, want) in [
        // Wholly after every closed end.
        ("gt2020", &["noend"][..]),
        ("ge2020", &["noend"]),
        ("sa2020", &[]),
        ("eb2020", &["closed", "nostart"]),
        ("lt2020", &["closed", "noend", "nostart"]),
        ("le2020", &["closed", "noend", "nostart"]),
        ("eq2020", &["noend"]),
        ("ne2020", &["closed", "nostart"]),
        // Wholly before every start.
        ("gt2010", &["closed", "noend", "nostart"]),
        ("ge2010", &["closed", "noend", "nostart"]),
        ("sa2010", &["closed", "noend"]),
        ("eb2010", &[]),
        ("lt2010", &["nostart"]),
        ("le2010", &["nostart"]),
        ("eq2010", &["nostart"]),
        ("ne2010", &["closed", "noend"]),
        // Inside the data.
        ("eq2018", &["closed", "noend", "nostart"]),
        ("ne2018", &[]),
    ] {
        assert_eq!(
            ids(&store, "Encounter", "date", query).await,
            want,
            "date={query}"
        );
    }
}

/// D8: `Period.end` of year, month or day precision covers that whole span.
#[tokio::test]
async fn partial_precision_period_end_covers_its_whole_span() {
    let store = seeded(
        "partial-end",
        &["Encounter"],
        &[
            encounter("month", Some(json!({"start": "2018-01", "end": "2018-02"}))),
            encounter("year", Some(json!({"start": "2016", "end": "2017"}))),
            encounter(
                "day",
                Some(json!({"start": "2019-05-01", "end": "2019-05-02"})),
            ),
        ],
    )
    .await;
    for (query, want) in [
        ("2018-02-15", &["month"][..]),
        ("ge2018-02-28", &["day", "month"]),
        ("gt2018-02-15", &["day", "month"]),
        ("gt2018-02", &["day"]),
        ("ge2018-03", &["day"]),
        ("eb2018-02-15", &["year"]),
        ("eb2018-03", &["month", "year"]),
        ("2017-12-31", &["year"]),
        ("ne2017-12-31", &["day", "month"]),
        ("gt2017", &["day", "month"]),
        ("2019-05-02T10:00:00Z", &["day"]),
        ("2019-05-03", &[]),
    ] {
        assert_eq!(
            ids(&store, "Encounter", "date", query).await,
            want,
            "date={query}"
        );
    }
}

/// D3: `\,` is a literal comma in every OR-split value.
#[tokio::test]
async fn escaped_commas_are_literal() {
    let store = seeded(
        "escaped-comma",
        &["Patient"],
        &[
            json!({"resourceType": "Patient", "id": "jr", "name": [{"family": "Smith, Jr"}],
                   "identifier": [{"system": "urn:s", "value": "a,b"}]}),
            json!({"resourceType": "Patient", "id": "smith", "name": [{"family": "Smith"}],
                   "identifier": [{"system": "urn:s", "value": "a"}]}),
        ],
    )
    .await;
    for (name, value, want) in [
        ("family:exact", r"Smith\, Jr", &["jr"][..]),
        ("family", r"smith\, j", &["jr"]),
        ("family:contains", r"h\, J", &["jr"]),
        ("identifier", r"urn:s|a\,b", &["jr"]),
        ("identifier", r"a\,b", &["jr"]),
        ("identifier", r"a\,b,a", &["jr", "smith"]),
        ("_id", r"jr\,smith", &[]),
        ("_id", "jr,smith", &["jr", "smith"]),
    ] {
        assert_eq!(
            ids(&store, "Patient", name, value).await,
            want,
            "{name}={value}"
        );
    }
}

/// D4: quantities sort by magnitude, not by their lexical form.
#[tokio::test]
async fn quantity_sort_is_numeric() {
    let obs = |id: &str, value: u32| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"}, "valueQuantity": {"value": value}})
    };
    let store = seeded(
        "numeric-sort",
        &["Observation"],
        &[obs("hundred", 100), obs("nine", 9), obs("ten", 10)],
    )
    .await;
    for (descending, want) in [
        (false, ["nine", "ten", "hundred"]),
        (true, ["hundred", "ten", "nine"]),
    ] {
        let got = store
            .search_full(
                "Observation",
                &[],
                10,
                0,
                &[SortKey {
                    code: "value-quantity".into(),
                    descending,
                }],
                false,
            )
            .await
            .expect("sorted search");
        assert_eq!(got.ids, want, "descending={descending}");
    }
}

/// D5 and D9 do not arise on SQLite; this pins that equality stays
/// case-sensitive and that `[` is not a wildcard.
#[tokio::test]
async fn equality_is_case_sensitive_and_brackets_are_literal() {
    let store = seeded(
        "literal",
        &["Patient", "Observation"],
        &[
            json!({"resourceType": "Patient", "id": "a", "name": [{"family": "a[bc]d"}]}),
            json!({"resourceType": "Patient", "id": "A", "name": [{"family": "abd"}]}),
            json!({"resourceType": "Observation", "id": "o", "status": "final",
                   "code": {"text": "x"}, "subject": {"reference": "Patient/a"}}),
        ],
    )
    .await;
    assert_eq!(
        ids(&store, "Observation", "subject", "Patient/a").await,
        ["o"]
    );
    assert!(
        ids(&store, "Observation", "subject", "Patient/A")
            .await
            .is_empty()
    );
    assert_eq!(ids(&store, "Patient", "_id", "A").await, ["A"]);
    assert!(
        ids(&store, "Patient", "family:exact", "ABD")
            .await
            .is_empty()
    );
    assert_eq!(
        ids(&store, "Patient", "family:contains", "[bc]").await,
        ["a"]
    );
}

/// D6: an acknowledged destructive upgrade that removes a whole resource type,
/// with data in its child tables, lands completely.
#[tokio::test]
async fn removing_a_resource_type_drops_all_its_tables() {
    let db = scratch("drop-type").join("fhir.sqlite");
    let full = sampled(&["Patient", "Basic"]);
    let store = SqliteStore::open(&db, Arc::new(full)).await.expect("open");
    store.init("full").await.expect("init");
    store
        .put(
            &json!({"resourceType": "Basic", "id": "b", "code": {"coding": [{"code": "c"}]},
                    "identifier": [{"value": "v"}]}),
            &Audit::cli(),
        )
        .await
        .expect("seed Basic");
    drop(store);

    let store = SqliteStore::open(&db, Arc::new(sampled(&["Patient"])))
        .await
        .expect("reopen");
    store.upgrade("reduced", true).await.expect("upgrade");
    assert_eq!(
        store.installed_checksum().await.expect("checksum"),
        Some("reduced".to_string())
    );
    let again = store.upgrade("reduced", true).await.expect("again");
    assert_eq!(again.destructive, 0);
}

/// D7: a history chain at `i64::MAX` refuses further versions with an error
/// from every writer, never a panic or a wrapped counter.
#[tokio::test]
async fn an_exhausted_version_counter_is_an_error() {
    let dir = scratch("overflow");
    let db = dir.join("fhir.sqlite");
    let map = Arc::new(sampled(&["Patient"]));
    let store = SqliteStore::open(&db, map).await.expect("open");
    store.init("overflow").await.expect("init");
    let patient = json!({"resourceType": "Patient", "id": "p"});
    store.put(&patient, &Audit::cli()).await.expect("v1");

    let schema = store.schema().to_string();
    let conn = rusqlite::Connection::open(dir.join(format!("fhir-{schema}.sqlite")))
        .expect("open attached db");
    let columns: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('patient_history')")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("columns")
        .collect::<Result<_, _>>()
        .expect("column names");
    let select: Vec<String> = columns
        .iter()
        .map(|c| {
            if c == "version_id" {
                i64::MAX.to_string()
            } else {
                format!("\"{c}\"")
            }
        })
        .collect();
    let list: Vec<String> = columns.iter().map(|c| format!("\"{c}\"")).collect();
    conn.execute_batch(&format!(
        "INSERT INTO patient_history ({}) SELECT {} FROM patient_history",
        list.join(", "),
        select.join(", ")
    ))
    .expect("plant the last version");
    drop(conn);

    for (what, message) in [
        ("put", store.put(&patient, &Audit::cli()).await.map(|_| ())),
        (
            "delete",
            store
                .delete("Patient", "p", &Audit::cli())
                .await
                .map(|_| ()),
        ),
        (
            "purge",
            store.purge("Patient", "p", &Audit::cli()).await.map(|_| ()),
        ),
    ] {
        let err = message.expect_err(what).to_string();
        assert!(err.contains("version_id overflow"), "{what}: {err}");
    }
    assert!(store.get("Patient", "p").await.expect("get").is_some());
}

#[tokio::test]
async fn a_money_search_honours_its_system_and_code() {
    let store = seeded(
        "money",
        &["Invoice"],
        &["usd", "eur"].map(|id| {
            json!({"resourceType": "Invoice", "id": id, "status": "issued",
               "totalGross": {"value": 100, "currency": id.to_uppercase()}})
        }),
    )
    .await;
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
        let got = ids(&store, "Invoice", "totalgross", query).await;
        assert_eq!(got, want, "totalgross={query}");
    }
}

/// P6.3b: a search needing more bound values than the engine takes is refused,
/// naming the limit; one within it is served.
#[tokio::test]
async fn a_search_too_big_for_the_engine_is_refused() {
    let store = seeded(
        "binds",
        &["Patient"],
        &[json!({"resourceType": "Patient", "id": "a"})],
    )
    .await;
    let ids = |n: usize| vec![("_id".to_string(), vec!["a"; n].join(","))];
    let page = store
        .search_page("Patient", &ids(999), 10, 0, &[], true, None)
        .await
        .expect("999 values");
    assert_eq!((page.ids.len(), page.total), (1, Some(1)), "999 values");
    let page = store
        .search_page("Patient", &ids(2000), 10, 0, &[], true, None)
        .await
        .expect("2000 values");
    assert_eq!((page.ids.len(), page.total), (1, Some(1)), "2000 values");
    let page = store
        .search_page("Patient", &ids(32764), 10, 0, &[], true, None)
        .await
        .expect("32764 values");
    assert_eq!((page.ids.len(), page.total), (1, Some(1)), "32764 values");
    // The same depth limit applies to an ordinary parameter's values and to a
    // parameter repeated, which are joined elsewhere.
    for params in [
        vec![("gender".to_string(), vec!["male"; 2000].join(","))],
        vec![("gender".to_string(), "male".to_string()); 2000],
    ] {
        store
            .search_page("Patient", &params, 10, 0, &[], true, None)
            .await
            .expect("2000 predicates");
    }
    match store
        .search_page("Patient", &ids(32765), 10, 0, &[], true, None)
        .await
    {
        Err(StoreError::Unsupported(msg)) => {
            assert!(msg.contains("32766"), "{msg}");
            assert!(!msg.contains("SELECT"), "{msg}");
        }
        other => panic!("should be refused, got {:?}", other.map(|o| o.ids)),
    }
}

/// P6.2g: `\|`, `\$` and `\\` stand for the character itself, so a value holding
/// the separator can be searched for.
#[tokio::test]
async fn escaped_separators_are_literal() {
    let patient = |id: &str, system: &str, value: &str, family: &str| {
        json!({"resourceType": "Patient", "id": id,
               "identifier": [{"system": system, "value": value}],
               "name": [{"family": family}]})
    };
    let weighed = json!({
        "resourceType": "Observation", "id": "o", "status": "final",
        "code": {"text": "x"},
        "valueQuantity": {"value": 5, "system": "http://u", "code": "m|g"}
    });
    let store = seeded(
        "escapes",
        &["Patient", "Observation"],
        &[
            patient("pipe", "http://s", "a|b", "A|B"),
            patient("slash", "http://s\\", "b", "C$D"),
            patient("plain", "http://s", "a", "E"),
            weighed,
        ],
    )
    .await;
    for (name, value, want) in [
        ("identifier", r"http://s|a\|b", &["pipe"][..]),
        ("identifier", r"a\|b", &["pipe"]),
        // An escaped backslash does not escape the separator after it.
        ("identifier", r"http://s\\|b", &["slash"]),
        ("identifier", r"http://s|a", &["plain"]),
        ("identifier", r"a\|b,a", &["pipe", "plain"]),
        ("family", r"A\|B", &["pipe"]),
        ("family", r"C\$D", &["slash"]),
    ] {
        assert_eq!(
            ids(&store, "Patient", name, value).await,
            want,
            "{name}={value}"
        );
    }
    assert_eq!(
        ids(&store, "Observation", "value-quantity", r"5|http://u|m\|g").await,
        ["o"]
    );
}

/// F-119: a point value with year, month or day precision covers that whole
/// span. `eq` means contained in the searched range; `gt`, `ge` and `eb`
/// use the end of the stored span.
#[tokio::test]
async fn partial_precision_point_dates_cover_their_span() {
    let born = |id: &str, d: &str| json!({"resourceType": "Patient", "id": id, "birthDate": d, "deceasedDateTime": d});
    let store = seeded(
        "partial-point",
        &["Patient"],
        &[
            born("y", "2018"),
            born("m", "2018-06"),
            born("d", "2018-06-15"),
            born("n", "2019-01-01"),
        ],
    )
    .await;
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
        // The same answers from a `date` column and from a timestamp one.
        for name in ["birthdate", "death-date"] {
            assert_eq!(
                ids(&store, "Patient", name, value).await,
                want,
                "{name}={value}"
            );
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
            assert_eq!(
                ids(&store, "Patient", name, value).await,
                want,
                "{name}={value}"
            );
        }
    }
}

/// F-211: the last day of 9999 is inside its own day, month and year, to the
/// last microsecond, for a date, a timestamp and a Period.
#[tokio::test]
async fn the_last_day_of_9999_is_found() {
    let born = |id: &str, d: &str| json!({"resourceType": "Patient", "id": id, "birthDate": d, "deceasedDateTime": d});
    let store = seeded(
        "last-day",
        &["Patient", "Observation", "Encounter"],
        &[
            born("day", "9999-12-31"),
            born("eve", "9999-12-30"),
            born("old", "1980"),
            born("year", "9999"),
            json!({"resourceType": "Observation", "id": "last", "status": "final",
                   "code": {"text": "x"}, "effectiveDateTime": "9999-12-31T23:59:59.999999Z"}),
            encounter(
                "closed",
                Some(json!({"start": "2020", "end": "9999-12-31"})),
            ),
            encounter("none", None),
            encounter("open", Some(json!({"start": "2020"}))),
        ],
    )
    .await;
    for (value, want) in [
        ("9999-12-31", &["day"][..]),
        ("9999-12", &["day", "eve"]),
        ("9999", &["day", "eve", "year"]),
        ("ne9999-12-31", &["eve", "old", "year"]),
        ("lt9999-12-31", &["eve", "old", "year"]),
        ("le9999-12-31", &["day", "eve", "old", "year"]),
        ("ge9999-12-31", &["day", "year"]),
        ("gt9999-12-31", &[]),
        ("sa9999-12-31", &[]),
        ("sa9999-12-30", &["day"]),
        ("eb9999-12-31", &["eve", "old"]),
    ] {
        for name in ["birthdate", "death-date"] {
            assert_eq!(
                ids(&store, "Patient", name, value).await,
                want,
                "{name}={value}"
            );
        }
    }
    for value in ["9999-12-31", "9999", "9999-12-31T23:59:59Z"] {
        assert_eq!(ids(&store, "Observation", "date", value).await, ["last"]);
    }
    for (value, want) in [
        ("9999-12-31", &["closed", "open"][..]),
        ("ne9999-12-31", &[]),
        ("le9999-12-31", &["closed", "open"]),
        ("gt9999-12-31", &["open"]),
        ("sa9999-12-31", &[]),
    ] {
        assert_eq!(
            ids(&store, "Encounter", "date", value).await,
            want,
            "Encounter {value}"
        );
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
    let store = seeded("l15a", &["Patient"], &docs).await;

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
        assert_eq!(
            ids(&store, "Patient", param, query).await,
            want,
            "{param}={query}"
        );
    }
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
}

/// Whole seconds since the epoch, from the clock and not through a time zone.
fn epoch_secs() -> i64 {
    let since = std::time::UNIX_EPOCH.elapsed().expect("a clock after 1970");
    i64::try_from(since.as_secs()).expect("seconds fit")
}

/// `P6.2h`: non-UTC process time zones (`UTC+14` / `UTC-11`) must not shift
/// date search boundaries, history `last_updated` UTC instants, or audit chain
/// verification. Runs each zone in a dedicated subprocess so `TZ` never races
/// peer tests.
///
/// Each child compares `last_updated` with its own clock before and after the
/// writes, so how long either child took does not matter, and a shift of either
/// offset is caught.
#[tokio::test]
async fn process_timezone_does_not_shift_date_search_or_sort_columns() {
    let Ok(offset) = std::env::var("FHIR_SQLITE_TZ_CHILD") else {
        let exe = std::env::current_exe().expect("test binary path");
        // POSIX zones, whose sign is the other way round. They need no zone
        // database, without which a named zone silently means UTC.
        for (tz, offset_hours) in [("<+14>-14", "14"), ("<-11>11", "-11")] {
            let output = std::process::Command::new(&exe)
                .env("TZ", tz)
                .env("FHIR_SQLITE_TZ_CHILD", offset_hours)
                .args([
                    "--exact",
                    "search_defects::process_timezone_does_not_shift_date_search_or_sort_columns",
                    "--nocapture",
                ])
                .output()
                .expect("spawn timezone subprocess");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("FHIR_TZ_CHECKED"),
                "TZ={tz} subprocess failed:\nstdout:\n{stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };
    let tz = std::env::var("TZ").expect("TZ");
    let sqlite = rusqlite::Connection::open_in_memory().expect("open");
    let instant = |sql: &str, text: &str| -> i64 {
        sqlite
            .query_row(sql, [text], |r| r.get(0))
            .expect("a time SQLite can read")
    };
    // The zone is in effect: midnight here is `offset` hours before midnight UTC.
    let midnight = "2018-06-15 00:00:00";
    assert_eq!(
        instant("SELECT unixepoch(?1)", midnight)
            - instant("SELECT unixepoch(?1, 'utc')", midnight),
        offset.parse::<i64>().expect("offset") * 3600,
        "TZ={tz} has no effect, so this test would prove nothing"
    );

    let docs = [
        json!({
            "resourceType": "Patient",
            "id": "tz-year",
            "birthDate": "2018",
            "deceasedDateTime": "2018-06-15T23:30:00"
        }),
        json!({
            "resourceType": "Patient",
            "id": "tz-day",
            "birthDate": "2018-06-15",
            "deceasedDateTime": "2018-06-16T01:30:00+02:00"
        }),
        json!({
            "resourceType": "Patient",
            "id": "tz-next",
            "birthDate": "2018-06-16",
            "deceasedDateTime": "2018-06-16T01:30:00Z"
        }),
    ];
    let before = epoch_secs();
    let store = seeded(&format!("tz{offset}"), &["Patient"], &docs).await;
    let after = epoch_secs();

    assert_eq!(
        ids(&store, "Patient", "birthdate", "2018-06-15").await,
        ["tz-day"],
        "TZ={tz} shifted birthdate point query"
    );
    assert_eq!(
        ids(&store, "Patient", "birthdate", "2018").await,
        ["tz-day", "tz-next", "tz-year"],
        "TZ={tz} shifted partial birthdate span query"
    );
    assert_eq!(
        ids(&store, "Patient", "death-date", "2018-06-15T23:30:00Z").await,
        ["tz-day", "tz-year"],
        "TZ={tz} shifted offsetless or +02:00 instant"
    );
    assert_eq!(
        ids(&store, "Patient", "death-date", "gt2018-06-15T23:30:00Z").await,
        ["tz-next"],
        "TZ={tz} shifted upper death-date bound"
    );

    let history = store.history("Patient", "tz-day").await.expect("history");
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].last_updated.len(),
        26,
        "{}",
        history[0].last_updated
    );
    let written = instant("SELECT unixepoch(?1)", &history[0].last_updated);
    assert!(
        (before..=after).contains(&written),
        "TZ={tz} leaked into last_updated: {} is {written}, written between {before} and {after}",
        history[0].last_updated
    );
    assert!(store.verify_audit().await.expect("verify").is_empty());
    println!("FHIR_TZ_CHECKED");
}

/// `P6.1`, F-38: a `where(system='email')` / `where(system='phone')` filter
/// must hold on the *same* `telecom` row as the matched value — two rows where
/// one carries `system='email'` and another carries the searched `value` under
/// `system='phone'` must never cross-match.
#[tokio::test]
async fn restricted_telecom_keeps_filter_on_same_row() {
    let docs = [
        json!({
            "resourceType": "Patient",
            "id": "p-cross",
            "telecom": [
                {"system": "email", "value": "other@example.org"},
                {"system": "phone", "value": "alice@example.org"}
            ]
        }),
        json!({
            "resourceType": "Patient",
            "id": "p-hit",
            "telecom": [
                {"system": "phone", "value": "+1-555-0100"},
                {"system": "email", "value": "alice@example.org"}
            ]
        }),
    ];
    let store = seeded("restricted_telecom", &["Patient"], &docs).await;

    assert_eq!(
        ids(&store, "Patient", "email", "alice@example.org").await,
        ["p-hit"]
    );
    assert_eq!(
        ids(&store, "Patient", "email", "email|alice@example.org").await,
        ["p-hit"]
    );
    assert!(
        ids(&store, "Patient", "email", "phone|alice@example.org")
            .await
            .is_empty()
    );
    assert_eq!(
        ids(&store, "Patient", "phone", "+1-555-0100").await,
        ["p-hit"]
    );
    assert_eq!(
        ids(&store, "Patient", "phone", "alice@example.org").await,
        ["p-cross"]
    );
}

/// `P6.1`, F-38: `relatedArtifact.where(type='...').resource` distinguishes
/// discriminators on the same row and unions with `library` for `depends-on`.
#[tokio::test]
async fn restricted_related_artifact_distinguishes_discriminators_and_union_depends_on() {
    let docs = [json!({
        "resourceType": "ActivityDefinition",
        "id": "ad-1",
        "status": "active",
        "library": ["http://example.org/Library/dep-lib"],
        "relatedArtifact": [
            {"type": "composed-of", "resource": "http://example.org/Plan/comp"},
            {"type": "predecessor", "resource": "http://example.org/Plan/pred"},
            {"type": "depends-on", "resource": "http://example.org/Library/dep-ra"}
        ]
    })];
    let store = seeded("restricted_ra", &["ActivityDefinition"], &docs).await;

    assert_eq!(
        ids(
            &store,
            "ActivityDefinition",
            "composed-of",
            "http://example.org/Plan/comp"
        )
        .await,
        ["ad-1"]
    );
    assert!(
        ids(
            &store,
            "ActivityDefinition",
            "composed-of",
            "http://example.org/Plan/pred"
        )
        .await
        .is_empty()
    );
    assert_eq!(
        ids(
            &store,
            "ActivityDefinition",
            "predecessor",
            "http://example.org/Plan/pred"
        )
        .await,
        ["ad-1"]
    );
    assert!(
        ids(
            &store,
            "ActivityDefinition",
            "predecessor",
            "http://example.org/Plan/comp"
        )
        .await
        .is_empty()
    );
    assert_eq!(
        ids(
            &store,
            "ActivityDefinition",
            "depends-on",
            "http://example.org/Library/dep-ra"
        )
        .await,
        ["ad-1"]
    );
    assert_eq!(
        ids(
            &store,
            "ActivityDefinition",
            "depends-on",
            "http://example.org/Library/dep-lib"
        )
        .await,
        ["ad-1"]
    );
    assert!(
        ids(
            &store,
            "ActivityDefinition",
            "depends-on",
            "http://example.org/Plan/comp"
        )
        .await
        .is_empty()
    );
}

/// `P6.1`, F-38: in R3 `RelatedArtifact.resource` is a `Reference`, so the
/// row filter must be enforced across direct search, chained reference search,
/// and `_include` (`refs_of`).
#[tokio::test]
async fn r3_restricted_reference_enforces_filter_in_search_chain_and_include() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite-map/assets/fhir-sqlite-relmap-r3.json.gz");
    let mut map = RelMap::from_gz_bytes(&std::fs::read(path).expect("R3 asset")).expect("R3 map");
    map.resources
        .retain(|k, _| matches!(k.as_str(), "ActivityDefinition" | "Library"));
    let store = SqliteStore::open(scratch("r3_restricted").join("fhir.sqlite"), Arc::new(map))
        .await
        .expect("open");
    store.init("r3-restricted").await.expect("init");
    let audit = Audit::default();
    for doc in [
        json!({"resourceType": "Library", "id": "lib-comp", "status": "active", "type": {"text": "logic"}, "title": "CompTitle"}),
        json!({"resourceType": "Library", "id": "lib-pred", "status": "active", "type": {"text": "logic"}, "title": "PredTitle"}),
        json!({
            "resourceType": "ActivityDefinition",
            "id": "ad-1",
            "status": "active",
            "relatedArtifact": [
                {"type": "composed-of", "resource": {"reference": "Library/lib-comp"}},
                {"type": "predecessor", "resource": {"reference": "Library/lib-pred"}}
            ]
        }),
    ] {
        store.put(&doc, &audit).await.expect("put");
    }

    assert_eq!(
        ids(
            &store,
            "ActivityDefinition",
            "composed-of",
            "Library/lib-comp"
        )
        .await,
        ["ad-1"]
    );
    assert!(
        ids(
            &store,
            "ActivityDefinition",
            "composed-of",
            "Library/lib-pred"
        )
        .await
        .is_empty()
    );
    assert_eq!(
        ids(
            &store,
            "ActivityDefinition",
            "composed-of:Library.title",
            "CompTitle"
        )
        .await,
        ["ad-1"]
    );
    assert!(
        ids(
            &store,
            "ActivityDefinition",
            "composed-of:Library.title",
            "PredTitle"
        )
        .await
        .is_empty()
    );
    let refs = store
        .refs_of("ActivityDefinition", &["ad-1".into()], "composed-of")
        .await
        .expect("refs_of");
    assert_eq!(refs, vec![("Library".to_string(), "lib-comp".to_string())]);
}

/// `P6.1`, `C0.11`: `QuestionnaireResponse.item-subject` uses
/// `where(extension(...).exists())` and must be refused as unsupported rather
/// than silently matching unflagged item answers.
#[tokio::test]
async fn questionnaire_response_item_subject_is_unsupported() {
    let store = seeded("qr_item_subject", &["QuestionnaireResponse"], &[]).await;
    let err = store
        .search(
            "QuestionnaireResponse",
            &[("item-subject".into(), "Patient/1".into())],
            10,
            0,
        )
        .await
        .expect_err("item-subject must be unsupported");
    assert!(
        matches!(err, StoreError::Unsupported(_)),
        "expected Unsupported, got {err:?}"
    );
}

/// `P6.1`: `Patient.deceased` (`Patient.deceased.exists() and Patient.deceased != false`)
/// matches both `deceasedBoolean: true` and `deceasedDateTime: "..."` for
/// `deceased=true`, and both `deceasedBoolean: false` and absent `deceased`
/// for `deceased=false`.
#[tokio::test]
async fn patient_deceased_boolean_presence_matches_choice_variants() {
    let docs = [
        json!({"resourceType": "Patient", "id": "p-bool-true", "deceasedBoolean": true}),
        json!({"resourceType": "Patient", "id": "p-dt", "deceasedDateTime": "2020-05-01"}),
        json!({"resourceType": "Patient", "id": "p-bool-false", "deceasedBoolean": false}),
        json!({"resourceType": "Patient", "id": "p-absent"}),
    ];
    let store = seeded("patient_deceased", &["Patient"], &docs).await;

    assert_eq!(
        ids(&store, "Patient", "deceased", "true").await,
        ["p-bool-true", "p-dt"]
    );
    assert_eq!(
        ids(&store, "Patient", "deceased", "|true").await,
        ["p-bool-true", "p-dt"]
    );
    assert_eq!(
        ids(&store, "Patient", "deceased", "false").await,
        ["p-absent", "p-bool-false"]
    );
    assert!(
        ids(&store, "Patient", "deceased", "urn:x|true")
            .await
            .is_empty()
    );
    assert!(ids(&store, "Patient", "deceased", "maybe").await.is_empty());
}

/// Finding 12: a date search looks at every date of a `Timing`, and `sa` and
/// `eb` ask about all of them together (`P6.1`).
#[tokio::test]
async fn a_timing_is_searched_by_date() {
    let obs = |id: &str, timing: Value| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
            "code": {"text": "x"}, "effectiveTiming": timing})
    };
    let store = seeded(
        "timing",
        &["Observation"],
        &[
            obs(
                "event",
                json!({"event": ["2019-01-01", "2021-06-01T10:00:00Z"]}),
            ),
            obs(
                "bounds",
                json!({"repeat": {"boundsPeriod": {"start": "2021-05-01", "end": "2021-07-01"}}}),
            ),
            obs("other", json!({"event": ["2020-02-02"]})),
        ],
    )
    .await;
    for (value, want) in [
        ("2021-06-01", &["bounds", "event"][..]),
        ("2021", &["bounds", "event"]),
        ("lt2020", &["event"]),
        // `sa` and `eb` are about every date of the Timing.
        ("sa2018", &["bounds", "event", "other"]),
        ("sa2020", &["bounds"]),
        ("eb2021", &["other"]),
        ("eb2022", &["bounds", "event", "other"]),
        ("2019,sa2020", &["bounds", "event"]),
    ] {
        assert_eq!(
            ids(&store, "Observation", "date", value).await,
            want,
            "date={value}"
        );
    }
    let err = store
        .search_full(
            "Observation",
            &[],
            10,
            0,
            &[SortKey {
                code: "date".into(),
                descending: false,
            }],
            false,
        )
        .await
        .expect_err("a parameter of several elements has no one order");
    assert!(matches!(err, StoreError::Unsupported(_)), "{err}");
}

/// Finding 12: a quantity search looks at a `Range` too. A missing bound is
/// open (`P6.1`).
#[tokio::test]
async fn a_range_is_searched_as_a_quantity() {
    let years = |v: i32| json!({"value": v, "unit": "a", "system": "http://unitsofmeasure.org", "code": "a"});
    let condition = |id: &str, range: Value| {
        json!({"resourceType": "Condition", "id": id,
            "clinicalStatus": {"coding": [{"code": "active"}]},
            "subject": {"reference": "Patient/p1"}, "onsetRange": range})
    };
    let store = seeded(
        "range",
        &["Condition"],
        &[
            condition("fifties", json!({"low": years(50), "high": years(54)})),
            condition("from30", json!({"low": years(30)})),
            condition("to10", json!({"high": years(10)})),
        ],
    )
    .await;
    for (query, want) in [
        ("gt40", &["fifties", "from30"][..]),
        ("ge54", &["fifties", "from30"]),
        ("gt54", &["from30"]),
        ("lt40", &["from30", "to10"]),
        ("lt30", &["to10"]),
        ("sa40", &["fifties"]),
        ("eb40", &["to10"]),
        ("52", &[]),
        ("ne52", &["fifties", "from30", "to10"]),
        ("gt40|http://unitsofmeasure.org|a", &["fifties", "from30"]),
        ("gt40|http://unitsofmeasure.org|mo", &[]),
        ("sa40|http://unitsofmeasure.org|a", &["fifties"]),
    ] {
        assert_eq!(
            ids(&store, "Condition", "onset-age", query).await,
            want,
            "onset-age={query}"
        );
    }
}
