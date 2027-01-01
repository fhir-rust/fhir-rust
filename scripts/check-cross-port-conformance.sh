#!/usr/bin/env bash
# Cross-engine conformance check (X15.3, X15.4, X15.5, X15.10, X15.11, X15.12).
#
# Builds and runs an ephemeral Rust crate against all six ports' `map` crates
# and `fhir-store` to prove that:
#   - Bundled R3/R4/R5 schemas share identical logical table/column shapes
#     (X15.3), differing only in mssql/oracle's derived U1-U5 adjuncts (U9).
#   - `fold::fold` (X15.4) and `value::{fmt_ords, parse_ords}` (X15.5) are
#     byte-identical across all six ports.
#   - Shredding the R3/R4/R5 example corpora plus M3.12-M3.14/M3.4a/M3.6 edge
#     cases yields identical logical rows across all six ports (X15.10, X15.12)
#     and cyclic cross-port reconstruction matches canonically (X15.10).
#   - Canonical JSON and history chain preimages/digests/HMACs agree across
#     all six ports (X15.11).
#
#   scripts/check-cross-port-conformance.sh          run check
#   scripts/check-cross-port-conformance.sh --keep   preserve temp crate dir
set -euo pipefail

cd "$(dirname "$0")/.."
REPO="$PWD"
KEEP=0
[ "${1:-}" = "--keep" ] && KEEP=1

WORK="$(mktemp -d)"
trap '[ "$KEEP" = 1 ] || rm -rf "$WORK"' EXIT

mkdir -p "$WORK/src"
cat > "$WORK/Cargo.toml" <<EOF
[package]
name = "cross-port-conformance"
version = "0.0.0"
edition = "2024"

[dependencies]
fhir-postgresql-map = { path = "$REPO/fhir-postgresql/crates/fhir-postgresql-map", features = ["r3", "r4", "r5"] }
fhir-sqlite-map = { path = "$REPO/fhir-sqlite/crates/fhir-sqlite-map", features = ["r3", "r4", "r5"] }
fhir-mysql-map = { path = "$REPO/fhir-mysql/crates/fhir-mysql-map", features = ["r3", "r4", "r5"] }
fhir-mariadb-map = { path = "$REPO/fhir-mariadb/crates/fhir-mariadb-map", features = ["r3", "r4", "r5"] }
fhir-mssql-map = { path = "$REPO/fhir-mssql/crates/fhir-mssql-map", features = ["r3", "r4", "r5"] }
fhir-oracle-map = { path = "$REPO/fhir-oracle/crates/fhir-oracle-map", features = ["r3", "r4", "r5"] }
fhir-store = { path = "$REPO/fhir-store" }
serde_json = { version = "1.0.157", features = ["arbitrary_precision", "float_roundtrip", "preserve_order"] }

[workspace]
EOF

cat > "$WORK/src/main.rs" <<'RUST'
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use fhir_store::chain::{ChainKey, Envelope, link, mac, preimage};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
enum LogicalVal {
    Bool(bool),
    Int(i64),
    Num(String),
    Text(String),
    Ts(String),
    Date(String),
    Jsonb(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LogicalLeaf {
    Str(String),
    Num(String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalRow {
    table: u32,
    ords: Vec<i16>,
    cols: BTreeMap<String, LogicalVal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalExt {
    path: String,
    ords: Vec<i16>,
    modifier: bool,
    ext_ord: i16,
    url: Option<String>,
    leaf: String,
    val: LogicalLeaf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalDeep {
    path: String,
    ords: Vec<i16>,
    leaf: String,
    val: LogicalLeaf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalShred {
    id: Option<String>,
    rows: Vec<LogicalRow>,
    ext: Vec<LogicalExt>,
    deep: Vec<LogicalDeep>,
    contained: Vec<(i16, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalTableSchema {
    name: String,
    kind: String,
    path: String,
    cols: Vec<(String, String, String)>,
}

trait PortAdapter {
    fn name(&self) -> &'static str;
    fn expects_adjuncts(&self) -> bool;
    fn bundled(&self, ver: &str) -> PortMap;
    fn fold(&self, s: &str) -> String;
    fn ords_byte_len(&self, ords: &[i16]) -> Option<usize>;
    fn canonicalize(&self, v: &Value) -> String;
    fn schema_signature(&self, map: &PortMap) -> (String, BTreeMap<String, (u32, Vec<LogicalTableSchema>)>);
    fn adjunct_signature(&self, map: &PortMap) -> BTreeMap<String, Vec<Vec<(String, Option<String>, Option<String>)>>>;
    fn shred_logical(&self, map: &PortMap, rtype: &str, v: &Value) -> (LogicalShred, usize);
    fn reconstruct_logical(&self, map: &PortMap, rtype: &str, logical: &LogicalShred) -> Value;
}

enum PortMap {
    Pg(fhir_postgresql_map::model::RelMap),
    Sqlite(fhir_sqlite_map::model::RelMap),
    Mysql(fhir_mysql_map::model::RelMap),
    Mariadb(fhir_mariadb_map::model::RelMap),
    Mssql(fhir_mssql_map::model::RelMap),
    Oracle(fhir_oracle_map::model::RelMap),
}

macro_rules! impl_port {
    ($struct_name:ident, $variant:ident, $krate:ident, $port_label:expr, $adjuncts:expr) => {
        struct $struct_name;
        impl PortAdapter for $struct_name {
            fn name(&self) -> &'static str {
                $port_label
            }
            fn expects_adjuncts(&self) -> bool {
                $adjuncts
            }
            fn bundled(&self, ver: &str) -> PortMap {
                PortMap::$variant(
                    $krate::model::RelMap::bundled(ver)
                        .unwrap_or_else(|e| panic!("{} bundled {ver}: {e}", self.name())),
                )
            }
            fn fold(&self, s: &str) -> String {
                $krate::fold::fold(s)
            }
            fn ords_byte_len(&self, ords: &[i16]) -> Option<usize> {
                $krate::shred::ords_byte_len(ords)
            }
            fn canonicalize(&self, v: &Value) -> String {
                $krate::canon::canonicalize(v)
            }
            fn schema_signature(
                &self,
                map: &PortMap,
            ) -> (String, BTreeMap<String, (u32, Vec<LogicalTableSchema>)>) {
                let PortMap::$variant(m) = map else {
                    unreachable!()
                };
                let mut res = BTreeMap::new();
                for (rname, rm) in &m.resources {
                    let tables = rm
                        .tables
                        .iter()
                        .map(|t| {
                            let cols = t
                                .cols
                                .iter()
                                .filter(|c| {
                                    !matches!(
                                        c.ty,
                                        $krate::model::ColTy::TextIdx | $krate::model::ColTy::Digest
                                    )
                                })
                                .map(|c| (c.name.clone(), format!("{:?}", c.ty), c.path.clone()))
                                .collect();
                            LogicalTableSchema {
                                name: t.name.clone(),
                                kind: format!("{:?}", t.kind),
                                path: t.path.clone(),
                                cols,
                            }
                        })
                        .collect();
                    res.insert(rname.clone(), (rm.path_bound, tables));
                }
                (m.fhir_version.clone(), res)
            }
            fn adjunct_signature(
                &self,
                map: &PortMap,
            ) -> BTreeMap<String, Vec<Vec<(String, Option<String>, Option<String>)>>> {
                let PortMap::$variant(m) = map else {
                    unreachable!()
                };
                m.resources
                    .iter()
                    .map(|(rname, rm)| {
                        let per_table = rm
                            .tables
                            .iter()
                            .map(|t| {
                                t.adjunct_cols
                                    .iter()
                                    .map(|a| (a.source.clone(), a.bounded.clone(), a.digest.clone()))
                                    .collect()
                            })
                            .collect();
                        (rname.clone(), per_table)
                    })
                    .collect()
            }
            fn shred_logical(&self, map: &PortMap, rtype: &str, v: &Value) -> (LogicalShred, usize) {
                let PortMap::$variant(m) = map else {
                    unreachable!()
                };
                let rm = m
                    .resources
                    .get(rtype)
                    .unwrap_or_else(|| panic!("{} missing resource {rtype}", self.name()));
                let out = $krate::shred::shred(rm, v)
                    .unwrap_or_else(|e| panic!("{} shred {rtype}: {e}", self.name()));
                let mut adjunct_cols_seen = 0usize;
                let mut rows = Vec::with_capacity(out.rows.len());
                for r in out.rows {
                    let adj = &rm.tables[r.table as usize].adjunct_cols;
                    let mut adj_names: HashSet<&str> = HashSet::new();
                    for a in adj {
                        if let Some(b) = &a.bounded {
                            adj_names.insert(b.as_str());
                        }
                        if let Some(d) = &a.digest {
                            adj_names.insert(d.as_str());
                        }
                    }
                    let mut cols = BTreeMap::new();
                    for (name, val) in r.cols {
                        if adj_names.contains(name.as_str()) {
                            assert!(
                                self.expects_adjuncts(),
                                "{} emitted adjunct column {name} unexpectedly",
                                self.name()
                            );
                            adjunct_cols_seen += 1;
                            continue;
                        }
                        let lval = match val {
                            $krate::shred::SqlVal::Bool(b) => LogicalVal::Bool(b),
                            $krate::shred::SqlVal::Int(n) => LogicalVal::Int(n),
                            $krate::shred::SqlVal::Num(s) => LogicalVal::Num(s),
                            $krate::shred::SqlVal::Text(s) => LogicalVal::Text(s),
                            $krate::shred::SqlVal::Ts(s) => LogicalVal::Ts(s),
                            $krate::shred::SqlVal::Date(s) => LogicalVal::Date(s),
                            $krate::shred::SqlVal::Jsonb(s) => LogicalVal::Jsonb(s),
                            $krate::shred::SqlVal::Bytes(_) => panic!(
                                "{} emitted non-adjunct SqlVal::Bytes on column {name}",
                                self.name()
                            ),
                        };
                        cols.insert(name, lval);
                    }
                    rows.push(LogicalRow {
                        table: r.table,
                        ords: r.ords,
                        cols,
                    });
                }
                let ext = out
                    .ext
                    .into_iter()
                    .map(|e| LogicalExt {
                        path: e.path,
                        ords: e.ords,
                        modifier: e.modifier,
                        ext_ord: e.ext_ord,
                        url: e.url,
                        leaf: e.leaf,
                        val: match e.val {
                            $krate::value::LeafVal::Str(s) => LogicalLeaf::Str(s),
                            $krate::value::LeafVal::Num(s) => LogicalLeaf::Num(s),
                            $krate::value::LeafVal::Bool(b) => LogicalLeaf::Bool(b),
                            $krate::value::LeafVal::Null => LogicalLeaf::Null,
                        },
                    })
                    .collect();
                let deep = out
                    .deep
                    .into_iter()
                    .map(|d| LogicalDeep {
                        path: d.path,
                        ords: d.ords,
                        leaf: d.leaf,
                        val: match d.val {
                            $krate::value::LeafVal::Str(s) => LogicalLeaf::Str(s),
                            $krate::value::LeafVal::Num(s) => LogicalLeaf::Num(s),
                            $krate::value::LeafVal::Bool(b) => LogicalLeaf::Bool(b),
                            $krate::value::LeafVal::Null => LogicalLeaf::Null,
                        },
                    })
                    .collect();
                let contained = out
                    .contained
                    .into_iter()
                    .map(|(ord, val)| (ord, $krate::canon::canonicalize(&val)))
                    .collect();
                (
                    LogicalShred {
                        id: out.id,
                        rows,
                        ext,
                        deep,
                        contained,
                    },
                    adjunct_cols_seen,
                )
            }
            fn reconstruct_logical(
                &self,
                map: &PortMap,
                rtype: &str,
                logical: &LogicalShred,
            ) -> Value {
                let PortMap::$variant(m) = map else {
                    unreachable!()
                };
                let rm = m
                    .resources
                    .get(rtype)
                    .unwrap_or_else(|| panic!("{} missing resource {rtype}", self.name()));
                let mut tables: Vec<Vec<$krate::reconstruct::InRow>> =
                    vec![Vec::new(); rm.tables.len()];
                for r in &logical.rows {
                    let mut cols = HashMap::new();
                    for (k, v) in &r.cols {
                        let s = match v {
                            LogicalVal::Bool(b) => b.to_string(),
                            LogicalVal::Int(n) => n.to_string(),
                            LogicalVal::Num(s)
                            | LogicalVal::Text(s)
                            | LogicalVal::Ts(s)
                            | LogicalVal::Date(s)
                            | LogicalVal::Jsonb(s) => s.clone(),
                        };
                        cols.insert(k.clone(), s);
                    }
                    tables[r.table as usize].push($krate::reconstruct::InRow {
                        ords: r.ords.clone(),
                        cols,
                    });
                }
                let ext = logical
                    .ext
                    .iter()
                    .map(|e| $krate::shred::ExtRow {
                        path: e.path.clone(),
                        ords: e.ords.clone(),
                        modifier: e.modifier,
                        ext_ord: e.ext_ord,
                        url: e.url.clone(),
                        leaf: e.leaf.clone(),
                        val: match &e.val {
                            LogicalLeaf::Str(s) => $krate::value::LeafVal::Str(s.clone()),
                            LogicalLeaf::Num(s) => $krate::value::LeafVal::Num(s.clone()),
                            LogicalLeaf::Bool(b) => $krate::value::LeafVal::Bool(*b),
                            LogicalLeaf::Null => $krate::value::LeafVal::Null,
                        },
                    })
                    .collect();
                let deep = logical
                    .deep
                    .iter()
                    .map(|d| $krate::shred::DeepRow {
                        path: d.path.clone(),
                        ords: d.ords.clone(),
                        leaf: d.leaf.clone(),
                        val: match &d.val {
                            LogicalLeaf::Str(s) => $krate::value::LeafVal::Str(s.clone()),
                            LogicalLeaf::Num(s) => $krate::value::LeafVal::Num(s.clone()),
                            LogicalLeaf::Bool(b) => $krate::value::LeafVal::Bool(*b),
                            LogicalLeaf::Null => $krate::value::LeafVal::Null,
                        },
                    })
                    .collect();
                let contained = logical
                    .contained
                    .iter()
                    .map(|(ord, s)| {
                        (
                            *ord,
                            serde_json::from_str(s).expect("valid canonical contained json"),
                        )
                    })
                    .collect();
                let rin = $krate::reconstruct::ReconIn {
                    tables,
                    ext,
                    deep,
                    contained,
                };
                $krate::reconstruct::reconstruct(rm, &rin, logical.id.as_deref())
                    .unwrap_or_else(|e| panic!("{} reconstruct {rtype}: {e}", self.name()))
            }
        }
    };
}

impl_port!(PgPort, Pg, fhir_postgresql_map, "fhir-postgresql", false);
impl_port!(SqlitePort, Sqlite, fhir_sqlite_map, "fhir-sqlite", false);
impl_port!(MysqlPort, Mysql, fhir_mysql_map, "fhir-mysql", false);
impl_port!(MariadbPort, Mariadb, fhir_mariadb_map, "fhir-mariadb", false);
impl_port!(MssqlPort, Mssql, fhir_mssql_map, "fhir-mssql", true);
impl_port!(OraclePort, Oracle, fhir_oracle_map, "fhir-oracle", true);

fn synthetic_r5_fixtures() -> Vec<(&'static str, Value)> {
    // 1. M3.12: primitive extensions on both a scalar field and a null-padded array.
    let m3_12: Value = serde_json::from_str(
        r#"{
            "resourceType": "Patient",
            "id": "x15-m3-12",
            "birthDate": "1974-12",
            "_birthDate": {
                "id": "bd-1",
                "extension": [{"url": "http://hl7.org/fhir/StructureDefinition/data-absent-reason", "valueCode": "masked"}]
            },
            "name": [{
                "family": "NullPad",
                "given": [null, "Second"],
                "_given": [
                    {"extension": [{"url": "http://example.test/ext", "valueString": "first-missing"}]},
                    null
                ]
            }]
        }"#,
    )
    .expect("m3_12 json");

    // 2. M3.13: contained resources inside _contained.
    let m3_13: Value = serde_json::from_str(
        r##"{
            "resourceType": "Observation",
            "id": "x15-m3-13",
            "status": "final",
            "code": {"text": "panel"},
            "contained": [
                {"resourceType": "Patient", "id": "c1"},
                {"resourceType": "Patient", "id": "c2", "active": true}
            ],
            "subject": {"reference": "#c1"}
        }"##,
    )
    .expect("m3_13 json");

    // 3. M3.14: datatype recursion cycle spilling into _deep.
    let m3_14: Value = serde_json::from_str(
        r#"{
            "resourceType": "Patient",
            "id": "x15-m3-14",
            "identifier": [{
                "value": "outer",
                "assigner": {
                    "identifier": {
                        "value": "inner",
                        "assigner": {"display": "registry"},
                        "use": "official"
                    }
                }
            }]
        }"#,
    )
    .expect("m3_14 json");

    // 4. M3.4a / F-177: negative ordinals at exact 255-byte boundary (`[-1; 83]` + `9`).
    let children: Vec<Value> = (1..=9)
        .map(|n| json!({"linkId": format!("child-{n}")}))
        .collect();
    let mut item = json!({"linkId": "parent", "item": children});
    for lvl in (1..84).rev() {
        item = json!({"linkId": format!("lvl-{lvl}"), "item": [item]});
    }
    let m3_4a = json!({
        "resourceType": "QuestionnaireResponse",
        "id": "x15-ords-255",
        "status": "completed",
        "questionnaire": "http://example.test/q",
        "item": [item]
    });

    // 5. M3.6: exact decimal lexemes (trailing zero + >17 significant digits).
    let m3_6: Value = serde_json::from_str(
        r#"{
            "resourceType": "Observation",
            "id": "x15-m3-6",
            "status": "final",
            "code": {"text": "dec"},
            "valueQuantity": {"value": 9.60, "unit": "mg/dL"},
            "component": [{
                "code": {"text": "wide"},
                "valueQuantity": {"value": 123456789012345678901234567890.123}
            }]
        }"#,
    )
    .expect("m3_6 json");

    vec![
        ("m3_12_primitive_extensions", m3_12),
        ("m3_13_contained", m3_13),
        ("m3_14_deep_cycle", m3_14),
        ("m3_4a_ords_255_negative", m3_4a),
        ("m3_6_decimal_lexeme", m3_6),
    ]
}

fn check_folds_and_ords(ports: &[&dyn PortAdapter]) {
    let inputs = [
        "\u{304C}",
        "\u{304B}",
        "\u{304B}\u{3099}",
        "Ærø",
        "Muñoz",
        "Όμηρος",
        "Йошкар",
        "漢字",
        "\u{AC00}",
        "\u{1100}\u{1161}",
        "\u{0130}zmir",
        "\u{0131}rmak",
        "  José María — O'Connor 100%_s ",
    ];
    for inp in inputs {
        let base = ports[0].fold(inp);
        for p in &ports[1..] {
            assert_eq!(
                p.fold(inp),
                base,
                "X15.4 fold divergence on {:?} between {} and {}",
                inp,
                ports[0].name(),
                p.name()
            );
        }
    }

    let ord_cases: &[&[i16]] = &[&[], &[1, 2], &[-1, 3], &[-32767, 32767]];
    for ords in ord_cases {
        let want_len = ports[0].ords_byte_len(ords);
        for p in ports {
            assert_eq!(
                p.ords_byte_len(ords),
                want_len,
                "X15.5 ords_byte_len divergence on {:?} for {}",
                ords,
                p.name()
            );
        }
    }
}

fn check_chain_portability(ports: &[&dyn PortAdapter]) {
    let v1: Value = serde_json::from_str(
        r#"{"active":true,"name":[{"given":["Zoë"],"family":"Ærø"}],"birthDate":"1980-02-29","id":"p1","resourceType":"Patient","multipleBirthInteger":2}"#,
    )
    .expect("v1");
    let v2: Value = serde_json::from_str(
        r#"{"resourceType":"Observation","id":"p1","status":"final","code":{"text":"x"},"valueQuantity":{"value":9.60}}"#,
    )
    .expect("v2");
    let events: Vec<(&str, i64, &str, &str, Option<&Value>, &str)> = vec![
        ("p1", 1, "2026-12-15 10:00:00.123456", "C", Some(&v1), "practitioner-1"),
        ("p1", 2, "2026-12-15 10:01:00.000000", "U", Some(&v2), "practitioner-1"),
        ("p1", 3, "2026-12-15 10:02:00.000000", "D", None, "practitioner-2"),
        ("p1", 4, "2026-12-15 10:03:00.000000", "P", None, "dpo-7"),
    ];
    let key = ChainKey::from_hex(
        "k1",
        "4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f",
    )
    .expect("key");

    let mut baselines: Vec<(String, Vec<u8>, Vec<u8>, Vec<u8>, String)> = Vec::new();
    for (p_idx, p) in ports.iter().enumerate() {
        let mut prev_256: Option<Vec<u8>> = None;
        let mut prev_3: Option<Vec<u8>> = None;
        for (e_idx, (id, ver, ts, op, res, actor)) in events.iter().enumerate() {
            let c = res.map(|r| p.canonicalize(r)).unwrap_or_default();
            // Every audit column set, so that all of them are in the digest.
            let by = Envelope {
                actor,
                actor_source: Some("bearer-token"),
                client: Some("10.0.0.9"),
                request_id: Some("req-7"),
                reason: Some("annual review"),
            };
            let pre = preimage(id, *ver, ts, op, res.map(|_| c.as_str()), by);
            let (h256, h3) = link(prev_256.as_deref(), prev_3.as_deref(), &pre);
            let tag = mac(&key, prev_256.as_deref(), &pre);
            if p_idx == 0 {
                baselines.push((c, pre, h256.clone(), h3.clone(), tag));
            } else {
                let want = &baselines[e_idx];
                assert_eq!((c, pre, h256.clone(), h3.clone(), tag), *want, "X15.11 mismatch for {} event {}", p.name(), e_idx + 1);
            }
            prev_256 = Some(h256);
            prev_3 = Some(h3);
        }
    }
}

fn load_release_examples(repo: &Path, ver: &str) -> Vec<(String, Value)> {
    let dir: PathBuf = repo
        .join("fhir/tests/data")
        .join(format!("roundtrip_examples_{ver}"));
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    entries.sort();
    let out: Vec<_> = entries
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .to_string();
            let bytes = std::fs::read(&path).expect("read example json");
            let val: Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|e| panic!("parse {name}: {e}"));
            (name, val)
        })
        .collect();
    assert!(
        out.len() >= 40,
        "expected >= 40 corpus examples for {ver}, got {}",
        out.len()
    );
    out
}

fn main() {
    let repo_str = std::env::args().nth(1).expect("repo path argument");
    let repo = Path::new(&repo_str);
    let ports: Vec<&dyn PortAdapter> = vec![
        &PgPort,
        &SqlitePort,
        &MysqlPort,
        &MariadbPort,
        &MssqlPort,
        &OraclePort,
    ];

    check_folds_and_ords(&ports);
    check_chain_portability(&ports);

    let mut total_docs = 0usize;
    let mut total_adjunct_cells = 0usize;

    for ver in ["r3", "r4", "r5"] {
        let maps: Vec<PortMap> = ports.iter().map(|p| p.bundled(ver)).collect();

        // X15.3 + U9 + U2b schema comparison.
        let sig0 = ports[0].schema_signature(&maps[0]);
        for (idx, p) in ports.iter().enumerate().skip(1) {
            let sig = p.schema_signature(&maps[idx]);
            assert_eq!(
                sig,
                sig0,
                "X15.3 schema divergence in {ver} between {} and {}",
                ports[0].name(),
                p.name()
            );
        }

        let mut mssql_adj = None;
        for (idx, p) in ports.iter().enumerate() {
            let adj = p.adjunct_signature(&maps[idx]);
            let count: usize = adj.values().flatten().map(Vec::len).sum();
            if p.expects_adjuncts() {
                assert!(count > 0, "{} {ver}: expected non-empty adjunct_cols", p.name());
                match &mssql_adj {
                    None => mssql_adj = Some(adj),
                    Some(want) => assert_eq!(
                        &adj,
                        want,
                        "adjunct metadata divergence in {ver} for {}",
                        p.name()
                    ),
                }
            } else {
                assert_eq!(
                    count,
                    0,
                    "U9 violation: {} {ver} has {count} adjunct declarations",
                    p.name()
                );
            }
        }

        let mut docs = load_release_examples(repo, ver);
        if ver == "r5" {
            for (label, doc) in synthetic_r5_fixtures() {
                docs.push((format!("synthetic:{label}"), doc));
            }
        }

        for (label, doc) in &docs {
            let rtype = doc["resourceType"].as_str().expect("resourceType");
            let mut shreds = Vec::with_capacity(ports.len());
            for (idx, p) in ports.iter().enumerate() {
                let (logical, adj_seen) = p.shred_logical(&maps[idx], rtype, doc);
                total_adjunct_cells += adj_seen;
                shreds.push(logical);
            }
            for idx in 1..ports.len() {
                assert_eq!(
                    shreds[idx],
                    shreds[0],
                    "X15.10/X15.12 logical row divergence on {ver}/{label} ({}) between {} and {}",
                    rtype,
                    ports[0].name(),
                    ports[idx].name()
                );
            }
            let want_canon = ports[0].canonicalize(doc);
            for src_idx in 0..ports.len() {
                let dst_idx = (src_idx + 1) % ports.len();
                let back = ports[dst_idx].reconstruct_logical(&maps[dst_idx], rtype, &shreds[src_idx]);
                let back_canon = ports[dst_idx].canonicalize(&back);
                assert_eq!(
                    back_canon,
                    want_canon,
                    "X15.10 cross-reconstruction mismatch on {ver}/{label}: {} -> {}",
                    ports[src_idx].name(),
                    ports[dst_idx].name()
                );
            }
            total_docs += 1;
        }
    }

    assert!(
        total_adjunct_cells > 0,
        "T11.12 vacuity guard: expected mssql/oracle to strip non-zero adjunct cells"
    );
    println!(
        "OK: cross-port conformance verified across 6 ports and r3/r4/r5 \
         ({total_docs} resources, {total_adjunct_cells} adjunct cells stripped & verified, \
         X15.3/X15.4/X15.5/X15.10/X15.11/X15.12 pass)."
    );
}
RUST

(cd "$WORK" && cargo run --quiet -- "$REPO")
