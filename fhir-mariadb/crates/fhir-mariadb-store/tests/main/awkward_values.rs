//! Awkward values survive the database (spec R4.2): text a column type, a
//! collation or a driver could change, dates at the edges of a date column,
//! and decimals as written.

use std::sync::Arc;

use fhir_mariadb_map::model::RelMap;
use fhir_mariadb_store::{Audit, mariadb::MariaDbStore as Store};
use serde_json::{Value, json};

use crate::common;

fn map(types: &[&str]) -> RelMap {
    let mut map = RelMap::bundled("r5").expect("map");
    map.resources.retain(|k, _| types.contains(&k.as_str()));
    map.schema = "fhir_mariadb_awkward".to_string();
    map
}

async fn store() -> Option<Store> {
    installed(map(&["Patient", "Observation"])).await
}

async fn installed(map: RelMap) -> Option<Store> {
    let store = Store::connect(common::dsn()?, Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("awkward").await.expect("init");
    Some(store)
}

async fn get(store: &Store, rtype: &str, id: &str) -> Option<Value> {
    store.get(rtype, id).await.expect("get")
}

async fn put(store: &Store, resource: &Value) -> Result<(), String> {
    store
        .put(resource, &Audit::default())
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Text FHIR allows, chosen for what a column type, a collation, a driver or
/// a literal could do to it. A store must accept it and return it unchanged.
fn allowed_text() -> Vec<(&'static str, String)> {
    let mut texts: Vec<(&'static str, String)> = [
        ("trailing space", "a "),
        ("leading space", " a"),
        ("only a space", " "),
        ("trailing tab", "a\t"),
        ("line ends", "a\r\nb\nc\rd\n"),
        ("no-break space", "a\u{a0}"),
        ("next line", "a\u{85}b"),
        ("line separator", "a\u{2028}b"),
        ("byte order mark", "\u{feff}x"),
        ("composed", "\u{e9}"),
        ("decomposed", "e\u{301}"),
        ("sharp s", "Straße"),
        ("dotted capital I", "İstanbul"),
        ("emoji", "🩺"),
        ("joined emoji", "👩\u{200d}⚕\u{fe0f}"),
        ("replacement character", "\u{fffd}"),
        ("private use", "\u{e000}"),
        ("last code point", "\u{10ffff}"),
        ("quotes", "O'Brien \"x\" \u{60}y\u{60}"),
        ("SQL", "'); DROP TABLE patient; --"),
        ("backslashes", "a\\b\\\\ \\' \\n \\0"),
        ("wildcards", "100%_[a-z]"),
        ("parameters", "$1 :1 ? @P1 &x {0}"),
        ("null as a word", "NULL"),
        ("true as a word", "true"),
        ("a number", "1.50"),
        ("a leading zero", "007"),
        ("an exponent", "1E5"),
        ("a date", "2020-01-01"),
        ("JSON", "{\"a\":[1]}"),
    ]
    .into_iter()
    .map(|(name, text)| (name, text.to_string()))
    .collect();
    for (name, unit, count) in [
        ("255 letters", "a", 255),
        ("256 letters", "a", 256),
        ("4000 letters", "a", 4000),
        ("4001 letters", "a", 4001),
        ("4000 bytes and a half character", "é", 2001),
        ("2001 emoji", "🩺", 2001),
        ("32768 letters", "a", 32_768),
        ("70000 letters", "a", 70_000),
    ] {
        texts.push((name, unit.repeat(count)));
    }
    texts.push(("a split at 4000", format!("{}🩺b", "a".repeat(3999))));
    texts
}

/// Text FHIR does not allow. Refusing it is right; changing it is not.
const FORBIDDEN_TEXT: &[(&str, &str)] = &[
    ("empty", ""),
    ("null character", "a\0b"),
    ("control character", "a\u{1}b"),
    ("unit separator", "\u{1f}"),
    ("delete", "\u{7f}"),
];

/// Dates and times FHIR allows, at the edges of what a date column holds.
const TIMES: &[&str] = &[
    "0001-01-01",
    "0001",
    "1000-01-01T00:00:00Z",
    "1582-10-04",
    "1582-10-10",
    "1582-10-14T23:59:59Z",
    "1582-10-15",
    "1752-09-05",
    "1900-02-28",
    "1969-12-31T23:59:59.999Z",
    "2000-02-29",
    "2016-12-31T23:59:60Z",
    "2020-01-01T00:00:00+14:00",
    "2020-01-01T00:00:00-12:00",
    "2020-01-01T00:00:00+00:00",
    "2020-01-01T00:00:00-00:00",
    "2020-01-01T10:00:00.1Z",
    "2020-01-01T10:00:00.100000Z",
    "2020-01-01T10:00:00.999999999Z",
    "2020-01-01T10:00:00.1234567890123Z",
    "2038-01-19T03:14:08Z",
    "9999-12-31",
    "9999-12-31T23:59:59Z",
    "9999-12-31T23:59:59.999999999Z",
    "9999-12-31T23:59:59-12:00",
    "9999-12-31T23:59:60Z",
    "0001-01-01T00:00:00+14:00",
];

/// Decimals, as written.
const DECIMALS: &[&str] = &[
    "0",
    "0.0",
    "-0.0",
    "0.10",
    "1.50",
    "100",
    "1E+2",
    "1e-7",
    "-1.5e3",
    "0.000000000000000001",
    "123456789012345678.123456789",
    "99999999999999999999999999999999999999",
    "0.1234567890123456789012345678901234567890",
];

fn patient(id: &str, text: &str) -> Value {
    json!({
        "resourceType": "Patient",
        "id": id,
        "identifier": [{"system": "http://example.org/s", "value": text}],
        "name": [{"family": text, "given": [text, "x", text], "_family": {
            "extension": [{"url": "http://example.org/e", "valueString": text}]
        }}],
        "contact": [{"name": {"text": text}}],
        "extension": [{"url": "http://example.org/e", "valueString": text}]
    })
}

fn observation(id: &str, time: &str, decimal: &str) -> Value {
    let decimal: Value = serde_json::from_str(decimal).expect("a number");
    json!({
        "resourceType": "Observation",
        "id": id,
        "status": "final",
        "code": {"text": "x"},
        "effectiveDateTime": time,
        "valueQuantity": {"value": decimal, "unit": "kg"},
        "extension": [{"url": "http://example.org/d", "valueDecimal": decimal}],
        "note": [{"time": time, "text": "x"}]
    })
}

/// What is wrong with how the store kept a resource, if anything.
async fn fault(store: &Store, resource: &Value, must_accept: bool) -> Option<String> {
    let rtype = resource["resourceType"].as_str().expect("type");
    let id = resource["id"].as_str().expect("id");
    if let Err(e) = put(store, resource).await {
        return must_accept.then(|| format!("refused: {e}"));
    }
    let current = get(store, rtype, id).await;
    if current.as_ref() != Some(resource) {
        return Some(format!("read back as {}", brief(current.as_ref())));
    }
    let entry = store.vread(rtype, id, 1).await.expect("vread");
    let kept = entry.and_then(|e| e.resource);
    if kept.as_ref() != Some(resource) {
        return Some(format!("version 1 is {}", brief(kept.as_ref())));
    }
    None
}

fn brief(resource: Option<&Value>) -> String {
    resource.map_or("nothing".into(), |v| {
        v.to_string().chars().take(600).collect()
    })
}

#[tokio::test]
async fn awkward_values_come_back_as_they_were_stored() {
    let Some(store) = store().await else {
        return;
    };
    let mut faults = Vec::new();
    let allowed = allowed_text();
    let texts = allowed
        .iter()
        .map(|(name, text)| (*name, text.as_str(), true))
        .chain(
            FORBIDDEN_TEXT
                .iter()
                .map(|(name, text)| (*name, *text, false)),
        );
    for (n, (name, text, must_accept)) in texts.enumerate() {
        let doc = patient(&format!("t{n}"), text);
        if let Some(f) = fault(&store, &doc, must_accept).await {
            faults.push(format!("{name}: {f}"));
        }
    }
    for (n, time) in TIMES.iter().enumerate() {
        let doc = observation(&format!("d{n}"), time, "1.0");
        if let Some(f) = fault(&store, &doc, true).await {
            faults.push(format!("{time}: {f}"));
        }
    }
    for (n, decimal) in DECIMALS.iter().enumerate() {
        let doc = observation(&format!("n{n}"), "2020", decimal);
        if let Some(f) = fault(&store, &doc, true).await {
            faults.push(format!("{decimal}: {f}"));
        }
    }
    // Documents, as scanned: 100 KB, 1 MB and 5 MB once decoded.
    for size in [100_000, 1_000_000, 5_000_000] {
        let doc = json!({
            "resourceType": "Patient",
            "id": format!("a{size}"),
            "photo": [{"contentType": "image/png", "data": "QUJD".repeat(size / 3)}]
        });
        if let Some(f) = fault(&store, &doc, true).await {
            faults.push(format!("{size} bytes attached: {f}"));
        }
    }
    assert!(
        faults.is_empty(),
        "{} faults:\n{}",
        faults.len(),
        faults.join("\n")
    );
}

/// M14.41: a schema installed with `TEXT` columns takes longer text once it is
/// upgraded, and keeps what it holds.
#[tokio::test]
async fn an_upgrade_widens_the_text_columns() {
    let Some(store) = store().await else {
        return;
    };
    for (table, column) in [
        ("patient", "language"),
        ("patient_photo", "data"),
        ("patient_name", "family"),
        ("patient_ext", "v_text"),
    ] {
        store
            .exec_raw(&format!(
                "ALTER TABLE `fhir_mariadb_awkward`.`{table}` MODIFY `{column}` TEXT"
            ))
            .await
            .expect("narrow");
    }
    let large = |id: &str| {
        let mut doc = patient(id, &"a".repeat(70_000));
        doc["photo"] = json!([{"data": "QUJD".repeat(20_000)}]);
        doc
    };
    let small = patient("small", "a ");
    assert_eq!(fault(&store, &small, true).await, None);
    assert!(put(&store, &large("refused")).await.is_err());

    store.upgrade("awkward", false).await.expect("upgrade");
    assert_eq!(get(&store, "Patient", "small").await.as_ref(), Some(&small));
    assert_eq!(fault(&store, &large("kept"), true).await, None);
}

/// M14.38 with M14.41: an older version's upgrade stopped after it made a table
/// with `TEXT` columns. This version carries on from there.
#[tokio::test]
async fn an_upgrade_an_older_version_began_can_be_finished() {
    let Some(old) = installed(map(&["Patient"])).await else {
        return;
    };
    let new = map(&["Patient", "Observation"]);
    let rm = &new.resources["Observation"];
    let create = fhir_mariadb_map::ddl::create_table(&new.schema, rm, rm.base_table());
    assert!(create.contains(" LONGTEXT"));
    old.exec_raw(&create.replace(" LONGTEXT", " TEXT"))
        .await
        .expect("left over");

    let store = Store::connect(common::dsn().expect("dsn"), Arc::new(new))
        .await
        .expect("connect");
    store.upgrade("newer", false).await.expect("upgrade");
    let mut doc = observation("o", "2020", "1.0");
    doc["code"]["text"] = "a".repeat(70_000).into();
    assert_eq!(fault(&store, &doc, true).await, None);
}
