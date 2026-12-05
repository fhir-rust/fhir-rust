//! Cursor paging against `_sort` (P6.3a, F-122) and fractional-second
//! date bounds (P6.2e, F-124).

use std::sync::Arc;

use fhir_oracle_store::StoreError;
use fhir_oracle_store::oracle::OracleStore;
use fhir_oracle_store::oracle_search::SortKey;
use serde_json::{Value, json};

use crate::live::{installed, put};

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
async fn check_cursor(store: &OracleStore) {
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
async fn check_fractions(store: &OracleStore) {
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
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    for r in patients() {
        put(&store, &r).await;
    }
    check_cursor(&store).await;
}

#[tokio::test]
async fn a_fractional_second_is_not_widened_to_a_whole_second() {
    let Some(store) = installed(&["Observation"]).await else {
        return;
    };
    for r in observations() {
        put(&store, &r).await;
    }
    check_fractions(&store).await;
}

/// R4.5a: `_total` and the page it describes come from one snapshot, whatever is
/// being written meanwhile.
#[tokio::test]
async fn a_total_agrees_with_its_page_under_concurrent_writes() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    for id in ["a", "b"] {
        put(&store, &json!({"resourceType": "Patient", "id": id})).await;
    }
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = tokio::spawn({
        let (store, done) = (store.clone(), done.clone());
        async move {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                store
                    .put(
                        &json!({"resourceType": "Patient", "id": "flicker"}),
                        &fhir_oracle_store::Audit::default(),
                    )
                    .await
                    .expect("put");
                store
                    .delete("Patient", "flicker", &fhir_oracle_store::Audit::default())
                    .await
                    .expect("delete");
            }
        }
    });
    let mut seen = std::collections::BTreeSet::new();
    let mut torn = Vec::new();
    // Until both sizes have been seen, so the writer is known to have overlapped.
    for i in 0..5000 {
        let page = store
            .search_page("Patient", &[], 100, 0, &[], true, None)
            .await
            .expect("search");
        seen.insert(page.ids.len());
        if page.total != i64::try_from(page.ids.len()).ok() {
            torn.push((page.total, page.ids.len()));
        }
        if i >= 300 && seen.len() > 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    writer.await.expect("writer");
    assert!(seen.len() > 1, "the writer never overlapped: {seen:?}");
    assert!(
        torn.is_empty(),
        "(_total, page length) disagreed {} times: {:?}",
        torn.len(),
        torn.first()
    );
}

/// M14.19a: a request that finds no idle session waits for one. With more
/// callers than the pool holds, all of them are served.
#[tokio::test]
async fn callers_beyond_the_pool_wait_for_a_session() {
    let Some(store) = installed(&["Patient"]).await else {
        return;
    };
    let store = Arc::new(store);
    let callers: Vec<_> = (0..40)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                for _ in 0..3 {
                    store
                        .search_page("Patient", &[], 10, 0, &[], true, None)
                        .await?;
                }
                Ok::<_, fhir_oracle_store::StoreError>(())
            })
        })
        .collect();
    for caller in callers {
        caller.await.expect("join").expect("served");
    }
}
