//! `M3.4a` / **F-177**: ordinal path (`ords`) width enforcement and
//! unboundedness across ports.
//!
//! MySQL (`M14.11`), MariaDB (`M14.11`), SQL Server (`M14.14`), and Oracle
//! (`M14.14`) declare `ords` as 255 bytes (`VARBINARY(255)` / `RAW(255)`).
//! PostgreSQL (`smallint[]`) and SQLite (`TEXT`) have no 255-byte ceiling.
//!
//! Each check below was mutation-verified (`T11.10`) by disabling
//! `check_ords_bound` in `shred.rs` and observing the 256-byte assertions fail
//! on the bounded ports.

use std::collections::HashMap;

use fhir_postgresql_map::canon::canonicalize;
use fhir_postgresql_map::ddl::ORDS_MAX_BYTES;
use fhir_postgresql_map::error::ShredError;
use fhir_postgresql_map::model::{RelMap, ResourceMap};
use fhir_postgresql_map::reconstruct::{InRow, ReconIn, reconstruct};
use fhir_postgresql_map::shred::{ShredOut, SqlVal, ords_byte_len, shred};
use serde_json::{Value, json};

fn to_recon(rm: &ResourceMap, out: &ShredOut) -> ReconIn {
    let mut tables: Vec<Vec<InRow>> = vec![Vec::new(); rm.tables.len()];
    for row in &out.rows {
        let mut cols = HashMap::new();
        for (name, val) in &row.cols {
            let text = match val {
                SqlVal::Bool(b) => b.to_string(),
                SqlVal::Int(n) => n.to_string(),
                SqlVal::Num(s) | SqlVal::Text(s) | SqlVal::Ts(s) | SqlVal::Date(s) => s.clone(),
                SqlVal::Jsonb(s) => s.clone(),
                SqlVal::Bytes(_) => continue,
            };
            cols.insert(name.clone(), text);
        }
        tables[row.table as usize].push(InRow {
            ords: row.ords.clone(),
            cols,
        });
    }
    ReconIn {
        tables,
        ext: out.ext.clone(),
        deep: out.deep.clone(),
        contained: out.contained.clone(),
    }
}

/// Build a nested `QuestionnaireResponse` whose outer chain uses single items
/// (`levels_outer` total levels) and whose innermost item carries `leaf_siblings`
/// direct `item` children (none if 0). `QuestionnaireResponse.item.item` pushes
/// negative ordinals (`-1`, `-2`, ...), so depth `D` with 1 leaf has
/// `ords = [1, -1, ..., -leaf_siblings]`.
fn nested_qr(levels_outer: usize, leaf_siblings: usize) -> Value {
    let mut item = if leaf_siblings == 0 {
        json!({"linkId": "leaf"})
    } else {
        let children: Vec<Value> = (1..=leaf_siblings)
            .map(|n| json!({"linkId": format!("child-{n}")}))
            .collect();
        json!({"linkId": "parent", "item": children})
    };
    for lvl in (1..levels_outer).rev() {
        item = json!({"linkId": format!("lvl-{lvl}"), "item": [item]});
    }
    json!({
        "resourceType": "QuestionnaireResponse",
        "id": "q",
        "status": "completed",
        "questionnaire": "http://example.test/q",
        "item": [item]
    })
}

/// Build a `Questionnaire` of `outer_levels` recursive `item` levels where every
/// outer level has 100 items and only index 100 recurses (`100` takes 3 ASCII
/// bytes per ordinal), ending with `leaf_siblings` child items at the leaf. The
/// final leaf carries an extension so `ExtRow.ords` is covered alongside
/// `Row.ords`.
fn multi_digit_questionnaire(outer_levels: usize, leaf_siblings: usize) -> Value {
    let mut child_array: Vec<Value> = (1..=leaf_siblings)
        .map(|n| {
            let mut leaf = json!({
                "linkId": format!("leaf-{n}"),
                "type": "string"
            });
            if n == leaf_siblings {
                leaf["extension"] = json!([{
                    "url": "http://example.test/ext",
                    "valueString": "v"
                }]);
            }
            leaf
        })
        .collect();
    for lvl in (1..=outer_levels).rev() {
        let mut level_items: Vec<Value> = (1..100)
            .map(|k| json!({"linkId": format!("pad-{lvl}-{k}"), "type": "string"}))
            .collect();
        level_items.push(json!({
            "linkId": format!("outer-{lvl}-100"),
            "type": "group",
            "item": child_array
        }));
        child_array = level_items;
    }
    json!({
        "resourceType": "Questionnaire",
        "id": "qm",
        "status": "active",
        "item": child_array
    })
}

fn assert_round_trips(rm: &ResourceMap, doc: &Value, expected_max_ords_bytes: usize) {
    let out = shred(rm, doc).expect("shred within port capacity must succeed");
    let max_seen = out
        .rows
        .iter()
        .map(|r| &r.ords)
        .chain(out.ext.iter().map(|e| &e.ords))
        .chain(out.deep.iter().map(|d| &d.ords))
        .filter_map(|o| ords_byte_len(o))
        .max()
        .expect("at least one row");
    assert_eq!(max_seen, expected_max_ords_bytes);
    let back =
        reconstruct(rm, &to_recon(rm, &out), out.id.as_deref()).expect("reconstruct must succeed");
    assert_eq!(canonicalize(&back), canonicalize(doc));
}

#[test]
fn ords_255_and_256_byte_boundaries_with_negative_and_multidigit_indices() {
    let map = RelMap::bundled("r5").expect("bundled r5");
    let qr = &map.resources["QuestionnaireResponse"];
    let q = &map.resources["Questionnaire"];

    // 1. Negative ordinals: 85 single-child levels `{1,-1,...,-1}` = 255 bytes
    //    must fit and round-trip on every port.
    assert_round_trips(qr, &nested_qr(85, 0), 255);

    // 2. Negative single-digit leaf index: 84 outer levels (252 bytes) + 9th
    //    leaf child `-9` (`{1,-1,...,-1,-9}`) = 255 bytes.
    assert_round_trips(qr, &nested_qr(84, 9), 255);

    // 3. Negative multi-digit leaf index: 84 outer levels + 10th leaf child
    //    `-10` (`{1,-1,...,-1,-10}`) = 256 bytes.
    let qr_256 = nested_qr(84, 10);
    // 4. Audit reproduction: 86 levels `{1,-1,...,-1}` = 258 bytes.
    let qr_258 = nested_qr(86, 0);

    // 5. Positive multi-digit indices + ExtRow: 63 levels of index `100`
    //    (253 bytes) + `,1` = 255 bytes vs `,10` = 256 bytes (below R5's
    //    path_bound = 384 so `M3.4a`, not `U12a`, is what runs).
    assert_round_trips(q, &multi_digit_questionnaire(63, 1), 255);
    let q_256 = multi_digit_questionnaire(63, 10);

    match ORDS_MAX_BYTES {
        Some(limit) => {
            assert_eq!(limit, 255);
            for (rm, doc, expected_name, expected_bytes) in [
                (qr, &qr_256, "QuestionnaireResponse", "256 bytes"),
                (qr, &qr_258, "QuestionnaireResponse", "258 bytes"),
                (q, &q_256, "Questionnaire", "256 bytes"),
            ] {
                let err = shred(rm, doc).expect_err("over-255 ordinal path must be refused");
                match err {
                    ShredError::At { path, msg } => {
                        assert!(path.starts_with("item.item"), "path: {path}");
                        assert!(msg.contains(expected_name), "{msg}");
                        assert!(msg.contains(expected_bytes), "{msg}");
                        assert!(msg.contains("M3.4a"), "{msg}");
                    }
                    other => panic!("expected ShredError::At, got {other:?}"),
                }
            }
        }
        None => {
            assert_round_trips(qr, &qr_256, 256);
            assert_round_trips(qr, &qr_258, 258);
            assert_round_trips(q, &q_256, 256);
        }
    }
}
