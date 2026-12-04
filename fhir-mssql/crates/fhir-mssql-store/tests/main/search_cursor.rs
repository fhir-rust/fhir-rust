//! Cursor paging against `_sort` (P6.3a, F-122) and fractional-second
//! date bounds (P6.2e, F-124).

use std::sync::Arc;

use fhir_mssql_map::model::RelMap;
use fhir_mssql_store::mssql::MsSqlStore;
use fhir_mssql_store::mssql_search::SortKey;
use fhir_mssql_store::{Audit, StoreError};
use serde_json::{Value, json};

use crate::common;

async fn installed(schema: &str, types: &[&str], docs: &[Value]) -> Option<MsSqlStore> {
    let dsn = common::dsn()?;
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-mssql-map/assets/fhir-mssql-relmap-r5.json.gz");
    let mut map = RelMap::from_gz_bytes(&std::fs::read(path).expect("asset")).expect("relmap");
    map.resources.retain(|k, _| types.contains(&k.as_str()));
    map.schema = schema.to_string();
    let store = MsSqlStore::connect(dsn, Arc::new(map))
        .await
        .expect("connect");
    store.drop_schema().await.expect("drop");
    store.init("cursor").await.expect("init");
    for r in docs {
        store.put(r, &Audit::default()).await.expect("seed");
    }
    Some(store)
}

fn sort_by(keys: &[(&str, bool)]) -> Vec<SortKey> {
    keys.iter()
        .map(|(code, descending)| SortKey {
            code: (*code).to_string(),
            descending: *descending,
        })
        .collect()
}

fn patients() -> Vec<Value> {
    // Mixed case and punctuation: a cursor compared under a different
    // collation from the ORDER BY loses or repeats one of these. The birth
    // dates run against id order and tie.
    [
        ("B", "1990-01-01"),
        ("C.2", "1980-01-01"),
        ("a", "2000-01-01"),
        ("c-1", "1980-01-01"),
        ("d", "1970-01-01"),
    ]
    .iter()
    .map(|(id, born)| json!({"resourceType": "Patient", "id": id, "birthDate": born}))
    .collect()
}

/// P6.3a: concatenated cursor pages equal the whole ordered result, and a
/// sort a cursor cannot follow is refused.
async fn check_cursor(store: &MsSqlStore) {
    for keys in [&[][..], &[("_id", false)], &[("_id", true)]] {
        let sort = sort_by(keys);
        let full = store
            .search_full("Patient", &[], 100, 0, &sort, false)
            .await
            .expect("full")
            .ids;
        assert_eq!(full.len(), 5, "{keys:?}");
        let mut paged: Vec<String> = Vec::new();
        loop {
            let after = paged.last().map(String::as_str);
            let page = store
                .search_page("Patient", &[], 2, 0, &sort, true, after)
                .await
                .expect("page");
            assert_eq!(page.total, Some(5), "{keys:?}");
            if page.ids.is_empty() {
                break;
            }
            paged.extend(page.ids);
            assert!(paged.len() <= 5, "{keys:?} repeats rows: {paged:?}");
        }
        assert_eq!(paged, full, "{keys:?}");
    }
    for keys in [
        &[("birthdate", false)][..],
        &[("_lastUpdated", true)],
        &[("_id", false), ("birthdate", false)],
    ] {
        let sort = sort_by(keys);
        store
            .search_full("Patient", &[], 2, 0, &sort, false)
            .await
            .expect("sorted without a cursor");
        let err = store
            .search_page("Patient", &[], 2, 0, &sort, false, Some("a"))
            .await
            .expect_err("a cursor cannot follow this order");
        assert!(
            matches!(&err, StoreError::Unsupported(m) if m.contains("cursor")),
            "{keys:?}: {err}"
        );
    }
}

fn observations() -> Vec<Value> {
    [
        ("before", "2026-12-03T12:00:00.122999Z"),
        ("start", "2026-12-03T12:00:00.123Z"),
        ("inside", "2026-12-03T12:00:00.123999Z"),
        ("end", "2026-12-03T12:00:00.124Z"),
        ("later", "2026-12-03T12:00:00.900Z"),
        ("nextsec", "2026-12-03T12:00:01.050Z"),
        ("rollin", "2026-12-31T23:59:59.999999Z"),
        ("rollout", "2027-01-01T00:00:00Z"),
    ]
    .iter()
    .map(|(id, at)| {
        json!({"resourceType": "Observation", "id": id, "status": "final",
               "code": {"text": "x"}, "effectiveDateTime": at})
    })
    .collect()
}

/// P6.2e: the upper bound of a timestamp follows the precision written.
async fn check_fractions(store: &MsSqlStore) {
    let rest = ["end", "later", "nextsec", "rollin", "rollout"];
    let upto = ["before", "inside", "start"];
    for (value, want) in [
        ("2026-12-03T12:00:00.123Z", &["inside", "start"][..]),
        ("2026-12-03T13:00:00.123+01:00", &["inside", "start"]),
        (
            "2026-12-03T12:00:00.12Z",
            &["before", "end", "inside", "start"],
        ),
        ("2026-12-03T12:00:00.123999Z", &["inside"]),
        ("2026-12-03T12:00:00.1239990Z", &["inside"]),
        (
            "2026-12-03T12:00:00Z",
            &["before", "end", "inside", "later", "start"],
        ),
        ("2026-12-31T23:59:59.999Z", &["rollin"]),
        ("2026-12-31T23:59:59.999999Z", &["rollin"]),
        ("le2026-12-03T12:00:00.123Z", &upto),
        ("gt2026-12-03T12:00:00.123Z", &rest),
        ("sa2026-12-03T12:00:00.123Z", &rest),
        (
            "ne2026-12-03T12:00:00.123Z",
            &["before", "end", "later", "nextsec", "rollin", "rollout"],
        ),
    ] {
        let mut got = store
            .search(
                "Observation",
                &[("date".to_string(), value.to_string())],
                100,
                0,
            )
            .await
            .expect("date search");
        got.sort();
        assert_eq!(got, want, "date={value}");
    }
}

#[tokio::test]
async fn a_cursor_follows_id_order_or_is_refused() {
    let Some(store) = installed("f122_cursor", &["Patient"], &patients()).await else {
        return;
    };
    check_cursor(&store).await;
}

#[tokio::test]
async fn a_fractional_second_is_not_widened_to_a_whole_second() {
    let Some(store) = installed("f122_fraction", &["Observation"], &observations()).await else {
        return;
    };
    check_fractions(&store).await;
}
