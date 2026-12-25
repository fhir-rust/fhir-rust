//! Reconstruction: relational rows → the original FHIR resource (JSON).
//!
//! The inverse of shredding. Consumption is audited: every stored row must be
//! used exactly once, so a map/schema mismatch or corrupted ordinal surfaces
//! as an integrity error instead of silent data loss.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

use crate::error::ShredError;
use crate::model::{Elem, ElemKind, Prim, PrimCol, ResourceMap, index};
use crate::shred::{DeepRow, ExtRow};
use crate::value::{LeafVal, unflatten};

/// One stored row read back: only non-null data columns, as their text images.
#[derive(Debug, Clone)]
pub struct InRow {
    pub ords: Vec<i16>,
    pub cols: HashMap<String, String>,
}

/// Everything stored for one resource instance.
#[derive(Debug, Default)]
pub struct ReconIn {
    /// Indexed parallel to `ResourceMap.tables`; system tables' entries stay
    /// empty.
    pub tables: Vec<Vec<InRow>>,
    pub ext: Vec<ExtRow>,
    pub deep: Vec<DeepRow>,
    pub contained: Vec<(i16, Value)>,
}

/// How many ordinals the lane (`neg`: negative, else positive) of one parent's
/// child ordinals holds, when they run `1..=n` without a gap.
///
/// The kids index only contains direct children (parent = ords); deeper
/// descendants of recursive tables have longer parents.
fn contiguous_lane(ix: &[i16], neg: bool, path: &str) -> Result<i16, ShredError> {
    let mut sorted: Vec<i16> = Vec::new();
    for o in ix
        .iter()
        .copied()
        .filter(|o| if neg { *o < 0 } else { *o > 0 })
    {
        // `i16::MIN` has no positive twin: stored data, so an integrity error.
        let abs = o
            .checked_abs()
            .ok_or_else(|| ShredError::integrity(format!("ordinal out of range in {path}")))?;
        sorted.push(abs);
    }
    sorted.sort_unstable();
    let n = i16::try_from(sorted.len())
        .map_err(|_| ShredError::integrity(format!("too many ordinals in {path}")))?;
    for (want, got) in (1..=n).zip(sorted.iter()) {
        if want != *got {
            return Err(ShredError::integrity(format!("ordinal gap in {path}")));
        }
    }
    Ok(n)
}

pub fn reconstruct(
    rm: &ResourceMap,
    input: &ReconIn,
    id: Option<&str>,
) -> Result<Value, ShredError> {
    let mut rows: Vec<HashMap<&[i16], &InRow>> = Vec::with_capacity(rm.tables.len());
    let mut kids: Vec<HashMap<&[i16], Vec<i16>>> = Vec::with_capacity(rm.tables.len());
    for trs in &input.tables {
        let mut m: HashMap<&[i16], &InRow> = HashMap::new();
        let mut k: HashMap<&[i16], Vec<i16>> = HashMap::new();
        for r in trs {
            if m.insert(r.ords.as_slice(), r).is_some() {
                return Err(ShredError::integrity("duplicate ords in one table"));
            }
            if let Some((last, parent)) = r.ords.split_last() {
                k.entry(parent).or_default().push(*last);
            }
        }
        for v in k.values_mut() {
            v.sort_unstable();
        }
        rows.push(m);
        kids.push(k);
    }

    // Extension attaches, grouped by (path, ords).
    let mut ext: HashMap<(String, Vec<i16>), Attach> = HashMap::new();
    let mut ext_kids: HashMap<(String, Vec<i16>), Vec<i16>> = HashMap::new();
    for e in &input.ext {
        let a = ext.entry((e.path.clone(), e.ords.clone())).or_default();
        if e.ext_ord == 0 {
            match &e.val {
                LeafVal::Str(s) if e.leaf == "id" => a.id = Some(s.clone()),
                _ => return Err(ShredError::integrity("malformed element-id ext row")),
            }
        } else {
            let side = if e.modifier { &mut a.mods } else { &mut a.exts };
            let entry = side
                .entry(e.ext_ord)
                .or_insert_with(|| (e.url.clone().unwrap_or_default(), Vec::new()));
            entry.1.push((e.leaf.clone(), e.val.clone()));
        }
        if let Some((last, parent)) = e.ords.split_last() {
            let k = ext_kids
                .entry((e.path.clone(), parent.to_vec()))
                .or_default();
            if !k.contains(last) {
                k.push(*last);
            }
        }
    }

    // Spill leaves, grouped by (path, ords).
    let mut deep: HashMap<(String, Vec<i16>), Leaves> = HashMap::new();
    for d in &input.deep {
        deep.entry((d.path.clone(), d.ords.clone()))
            .or_default()
            .push((d.leaf.clone(), d.val.clone()));
    }

    let mut rc = Rc {
        rm,
        rows,
        kids,
        ext,
        ext_kids,
        deep,
        contained: &input.contained,
        rows_used: 0,
        rows_total: input
            .tables
            .iter()
            .map(Vec::len)
            .try_fold(0_usize, usize::checked_add)
            .ok_or_else(|| ShredError::integrity("stored row count overflows usize"))?,
    };

    if !rc.rows[0].contains_key(&[][..]) {
        return Err(ShredError::integrity("missing base row"));
    }
    rc.rows_used += 1; // the base row

    let body = rc.walk_node(rm.root, 0, &[], "")?;
    let mut out = Map::new();
    out.insert("resourceType".to_string(), Value::String(rm.name.clone()));
    if let Some(id) = id {
        out.insert("id".to_string(), Value::String(id.to_string()));
    }
    for (k, v) in body {
        out.insert(k, v);
    }

    if rc.rows_used != rc.rows_total {
        return Err(ShredError::integrity(
            match rc.rows_total.checked_sub(rc.rows_used) {
                Some(unconsumed) => format!(
                    "{unconsumed} of {} stored rows unconsumed — ordinal gap or map mismatch",
                    rc.rows_total
                ),
                None => format!(
                    "{} rows consumed but only {} stored — map mismatch",
                    rc.rows_used, rc.rows_total
                ),
            },
        ));
    }
    if let Some((p, o)) = rc.ext.keys().next() {
        return Err(ShredError::integrity(format!(
            "unconsumed extension rows at {p:?} {o:?}"
        )));
    }
    if let Some((p, o)) = rc.deep.keys().next() {
        return Err(ShredError::integrity(format!(
            "unconsumed spill rows at {p:?} {o:?}"
        )));
    }
    Ok(Value::Object(out))
}

/// Leaves of one extension instance: (leaf path, value).
type Leaves = Vec<(String, LeafVal)>;
/// One attach point's extensions by array ordinal: (url, leaves).
type ExtGroup = BTreeMap<i16, (String, Leaves)>;

#[derive(Default)]
struct Attach {
    id: Option<String>,
    exts: ExtGroup,
    mods: ExtGroup,
}

struct Rc<'a> {
    rm: &'a ResourceMap,
    rows: Vec<HashMap<&'a [i16], &'a InRow>>,
    kids: Vec<HashMap<&'a [i16], Vec<i16>>>,
    ext: HashMap<(String, Vec<i16>), Attach>,
    ext_kids: HashMap<(String, Vec<i16>), Vec<i16>>,
    deep: HashMap<(String, Vec<i16>), Leaves>,
    contained: &'a [(i16, Value)],
    rows_used: usize,
    rows_total: usize,
}

fn jp(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else {
        format!("{prefix}.{seg}")
    }
}

fn plus(ords: &[i16], i: i16) -> Vec<i16> {
    let mut v = ords.to_vec();
    v.push(i);
    v
}

impl<'a> Rc<'a> {
    /// Build the object content for one node at (table, ords). Returns an
    /// empty map when nothing is stored there (element absent).
    fn walk_node(
        &mut self,
        node: u32,
        table: u32,
        ords: &[i16],
        jpath: &str,
    ) -> Result<Map<String, Value>, ShredError> {
        let mut out = Map::new();

        // Element id / extensions attached to this object.
        if !self.ext.is_empty()
            && let Some(a) = self.ext.remove(&(jpath.to_string(), ords.to_vec()))
        {
            if let Some(id) = &a.id {
                out.insert("id".to_string(), Value::String(id.clone()));
            }
            if !a.exts.is_empty() {
                out.insert("extension".to_string(), build_ext_array(&a.exts)?);
            }
            if !a.mods.is_empty() {
                out.insert("modifierExtension".to_string(), build_ext_array(&a.mods)?);
            }
        }

        let row: Option<&InRow> = self.rows[index(table)].get(ords).copied();
        let rm = self.rm;
        for elem in &rm.node(node).elems {
            self.emit_elem(elem, row, table, ords, jpath, &mut out)?;
        }
        Ok(out)
    }

    fn emit_elem(
        &mut self,
        elem: &'a Elem,
        row: Option<&'a InRow>,
        table: u32,
        ords: &[i16],
        jpath: &str,
        out: &mut Map<String, Value>,
    ) -> Result<(), ShredError> {
        match &elem.kind {
            ElemKind::Choice(variants) => {
                match elem.table {
                    Some(t) => {
                        let o = plus(ords, 1);
                        let Some(srow) = self.take_row(t, &o) else {
                            return Ok(());
                        };
                        for var in variants {
                            self.emit_elem(var, Some(srow), t, &o, jpath, out)?;
                        }
                    }
                    None => {
                        for var in variants {
                            self.emit_elem(var, row, table, ords, jpath, out)?;
                        }
                    }
                }
                Ok(())
            }
            ElemKind::Prim(pc) => {
                if elem.repeats {
                    let t = elem.table.expect("repeating prim has a table");
                    self.emit_prim_array(elem, pc, t, ords, jpath, out)
                } else {
                    let epath = jp(jpath, &elem.json);
                    if let Some(text) = row.and_then(|r| r.cols.get(&pc.col)) {
                        out.insert(elem.json.clone(), prim_json(pc.prim, text)?);
                    }
                    self.emit_prim_ext(&epath, ords, &format!("_{}", elem.json), out)?;
                    Ok(())
                }
            }
            ElemKind::RefStr(rc) => {
                let epath = jp(jpath, &elem.json);
                if let Some(r) = row {
                    if let (Some(t), Some(i)) = (r.cols.get(&rc.c_type), r.cols.get(&rc.c_id)) {
                        out.insert(elem.json.clone(), Value::String(format!("{t}/{i}")));
                    } else if let Some(u) = r.cols.get(&rc.c_url) {
                        out.insert(elem.json.clone(), Value::String(u.clone()));
                    }
                }
                self.emit_prim_ext(&epath, ords, &format!("_{}", elem.json), out)?;
                Ok(())
            }
            ElemKind::Group(child) => {
                let child = *child;
                let epath = jp(jpath, &elem.json);
                if elem.repeats {
                    let t = elem.table.expect("repeating group has a table");
                    let indexes = self.contiguous_kids(t, ords, elem.neg_lane, &epath)?;
                    if indexes == 0 {
                        return Ok(());
                    }
                    let mut arr = Vec::with_capacity(index(indexes));
                    for i in 1..=indexes {
                        let o = plus(ords, if elem.neg_lane { -i } else { i });
                        self.take_row(t, &o).ok_or_else(|| {
                            ShredError::integrity(format!("ordinal gap in {epath}"))
                        })?;
                        let m = self.walk_node(child, t, &o, &epath)?;
                        arr.push(Value::Object(m));
                    }
                    out.insert(elem.json.clone(), Value::Array(arr));
                } else {
                    match elem.table {
                        Some(t) => {
                            let o = plus(ords, if elem.neg_lane { -1 } else { 1 });
                            if self.take_row(t, &o).is_none() {
                                return Ok(());
                            }
                            let m = self.walk_node(child, t, &o, &epath)?;
                            if !m.is_empty() {
                                out.insert(elem.json.clone(), Value::Object(m));
                            }
                        }
                        None => {
                            let m = self.walk_node(child, table, ords, &epath)?;
                            if !m.is_empty() {
                                out.insert(elem.json.clone(), Value::Object(m));
                            }
                        }
                    }
                }
                Ok(())
            }
            ElemKind::Spill => {
                let epath = jp(jpath, &elem.json);
                if elem.repeats {
                    let mut arr = Vec::new();
                    let mut i: i16 = 1;
                    while let Some(leaves) = self.deep.remove(&(epath.clone(), plus(ords, i))) {
                        arr.push(unflatten(&leaves)?);
                        let Some(next) = i.checked_add(1) else {
                            return Err(ShredError::integrity(format!(
                                "spill ordinal overflow in {epath}"
                            )));
                        };
                        i = next;
                    }
                    if !arr.is_empty() {
                        out.insert(elem.json.clone(), Value::Array(arr));
                    }
                } else if let Some(leaves) = self.deep.remove(&(epath.clone(), ords.to_vec())) {
                    out.insert(elem.json.clone(), unflatten(&leaves)?);
                }
                Ok(())
            }
            ElemKind::ResourceValue(col) => {
                if let Some(text) = row.and_then(|r| r.cols.get(col)) {
                    let v: Value = serde_json::from_str(text)
                        .map_err(|e| ShredError::integrity(e.to_string()))?;
                    out.insert(elem.json.clone(), v);
                }
                Ok(())
            }
            ElemKind::Contained => {
                if !self.contained.is_empty() {
                    let mut items: Vec<(i16, Value)> = self.contained.to_vec();
                    items.sort_by_key(|(o, _)| *o);
                    out.insert(
                        elem.json.clone(),
                        Value::Array(items.into_iter().map(|(_, v)| v).collect()),
                    );
                }
                Ok(())
            }
        }
    }

    /// Count and verify contiguous child indexes ±1..=±n under
    /// (table, ords), looking only at this element's lane sign — recursion
    /// lanes (see `Elem::neg_lane`) share tables but never signs.
    fn contiguous_kids(
        &self,
        t: u32,
        ords: &[i16],
        neg: bool,
        path: &str,
    ) -> Result<i16, ShredError> {
        let Some(ix) = self.kids[index(t)].get(ords) else {
            return Ok(0);
        };
        contiguous_lane(ix, neg, path)
    }

    fn take_row(&mut self, t: u32, ords: &[i16]) -> Option<&'a InRow> {
        let r = self.rows[index(t)].get(ords).copied();
        if r.is_some() {
            self.rows_used += 1;
        }
        r
    }

    fn emit_prim_array(
        &mut self,
        elem: &Elem,
        pc: &PrimCol,
        t: u32,
        ords: &[i16],
        jpath: &str,
        out: &mut Map<String, Value>,
    ) -> Result<(), ShredError> {
        let epath = jp(jpath, &elem.json);
        let max_row = self.kids[index(t)]
            .get(ords)
            .and_then(|v| v.last().copied())
            .unwrap_or(0);
        let max_ext = self
            .ext_kids
            .get(&(epath.clone(), ords.to_vec()))
            .and_then(|v| v.iter().max().copied())
            .unwrap_or(0);
        let len = max_row.max(max_ext);
        if len == 0 {
            return Ok(());
        }
        let cap = usize::try_from(len)
            .map_err(|_| ShredError::integrity(format!("negative ordinal in {epath}")))?;
        let mut vals = Vec::with_capacity(cap);
        let mut pexts = Vec::with_capacity(cap);
        let mut any_val = false;
        let mut any_ext = false;
        for i in 1..=len {
            let o = plus(ords, i);
            match self.take_row(t, &o) {
                Some(r) => match r.cols.get(&pc.col) {
                    Some(text) => {
                        vals.push(prim_json(pc.prim, text)?);
                        any_val = true;
                    }
                    None => vals.push(Value::Null),
                },
                None => vals.push(Value::Null),
            }
            match self.build_prim_ext(&epath, &o)? {
                Some(v) => {
                    pexts.push(v);
                    any_ext = true;
                }
                None => pexts.push(Value::Null),
            }
        }
        if any_val {
            out.insert(elem.json.clone(), Value::Array(vals));
        }
        if any_ext {
            out.insert(format!("_{}", elem.json), Value::Array(pexts));
        }
        Ok(())
    }

    fn emit_prim_ext(
        &mut self,
        epath: &str,
        ords: &[i16],
        key: &str,
        out: &mut Map<String, Value>,
    ) -> Result<(), ShredError> {
        if let Some(v) = self.build_prim_ext(epath, ords)? {
            out.insert(key.to_string(), v);
        }
        Ok(())
    }

    fn build_prim_ext(&mut self, epath: &str, ords: &[i16]) -> Result<Option<Value>, ShredError> {
        if self.ext.is_empty() {
            return Ok(None);
        }
        let Some(a) = self.ext.remove(&(epath.to_string(), ords.to_vec())) else {
            return Ok(None);
        };
        let mut m = Map::new();
        if let Some(id) = &a.id {
            m.insert("id".to_string(), Value::String(id.clone()));
        }
        if !a.exts.is_empty() {
            m.insert("extension".to_string(), build_ext_array(&a.exts)?);
        }
        if !a.mods.is_empty() {
            return Err(ShredError::integrity(
                "modifier extension attached to a primitive",
            ));
        }
        Ok(Some(Value::Object(m)))
    }
}

fn build_ext_array(exts: &ExtGroup) -> Result<Value, ShredError> {
    let mut arr = Vec::with_capacity(exts.len());
    for (i, (ord, (url, leaves))) in exts.iter().enumerate() {
        // Reject negative ordinals as well as gaps (`usize::try_from` fails on < 0,
        // whereas `unsigned_abs()` would map `-1` to `1`).
        if usize::try_from(*ord).ok() != Some(i + 1) {
            return Err(ShredError::integrity("extension ordinal gap"));
        }
        let inner = unflatten(leaves)?;
        let mut m = Map::new();
        m.insert("url".to_string(), Value::String(url.clone()));
        if let Value::Object(im) = inner {
            for (k, v) in im {
                m.insert(k, v);
            }
        } else {
            return Err(ShredError::integrity("extension content is not an object"));
        }
        arr.push(Value::Object(m));
    }
    Ok(Value::Array(arr))
}

/// Parse a column's text image back into its JSON form.
fn prim_json(prim: Prim, text: &str) -> Result<Value, ShredError> {
    Ok(match prim {
        Prim::Bool => match text {
            "true" | "t" => Value::Bool(true),
            "false" | "f" => Value::Bool(false),
            _ => return Err(ShredError::integrity(format!("bad boolean image {text:?}"))),
        },
        Prim::Int => {
            let n: i64 = text
                .parse()
                .map_err(|_| ShredError::integrity(format!("bad integer image {text:?}")))?;
            Value::Number(serde_json::Number::from(n))
        }
        Prim::Int64 => Value::String(text.to_string()),
        Prim::Decimal => Value::Number(crate::value::number(text)?),
        Prim::Date | Prim::DateTime | Prim::Instant | Prim::Time | Prim::Str => {
            Value::String(text.to_string())
        }
    })
}

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn contiguous_lane_counts_a_gapless_positive_lane() {
        assert_eq!(contiguous_lane(&[3, 1, 2], false, "p").unwrap(), 3);
        assert_eq!(contiguous_lane(&[], false, "p").unwrap(), 0);
    }

    #[test]
    fn contiguous_lane_counts_a_gapless_negative_lane() {
        assert_eq!(contiguous_lane(&[-2, -1, 5], true, "p").unwrap(), 2);
    }

    #[test]
    fn contiguous_lane_refuses_a_gap_by_path() {
        let err = contiguous_lane(&[1, 3], false, "Patient.name").unwrap_err();
        assert!(
            err.to_string().contains("ordinal gap in Patient.name"),
            "{err}"
        );
    }

    #[test]
    fn contiguous_lane_refuses_more_rows_than_ordinals() {
        let err = contiguous_lane(&[1; 32_768], false, "Patient.name").unwrap_err();
        assert!(
            err.to_string()
                .contains("too many ordinals in Patient.name"),
            "{err}"
        );
    }

    #[test]
    fn contiguous_lane_refuses_i16_min_instead_of_panicking() {
        // `i16::MIN.abs()` panics in debug and returns `i16::MIN` in release.
        let err = contiguous_lane(&[i16::MIN], true, "Patient.name").unwrap_err();
        assert!(
            err.to_string()
                .contains("ordinal out of range in Patient.name"),
            "{err}"
        );
    }

    #[test]
    fn reconstruct_covers_all_elem_kinds_and_integrity_errors() {
        use crate::model::{Node, RefCols, Table, TableKind};
        use crate::shred::{DeepRow, ExtRow, SqlVal, shred};
        use serde_json::json;

        let mk_table = |name: &str, kind: TableKind| Table {
            name: name.into(),
            kind,
            path: String::new(),
            cols: vec![],
            norm_cols: vec![],
            adjunct_cols: vec![],
        };
        let prim = |name: &str, col: &str, p: Prim| Elem {
            json: name.into(),
            path: String::new(),
            repeats: false,
            required: false,
            table: None,
            neg_lane: false,
            binding: None,
            kind: ElemKind::Prim(PrimCol {
                col: col.into(),
                prim: p,
                sort: None,
                lexical: None,
            }),
        };
        let rm = ResourceMap {
            name: "Thing".into(),
            root: 0,
            tables: vec![
                mk_table("thing", TableKind::Base),
                mk_table("thing_val", TableKind::Elem),
                mk_table("thing_tags", TableKind::Elem),
                mk_table("thing_split", TableKind::Elem),
                mk_table("thing_rep", TableKind::Elem),
            ],
            nodes: vec![
                Node {
                    elems: vec![
                        prim("s", "s", Prim::Str),
                        prim("b", "b", Prim::Bool),
                        prim("i", "i", Prim::Int),
                        prim("i64", "i64", Prim::Int64),
                        prim("dec", "dec", Prim::Decimal),
                        Elem {
                            json: "ref".into(),
                            path: String::new(),
                            repeats: false,
                            required: false,
                            table: None,
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::RefStr(RefCols {
                                c_type: "ref_type".into(),
                                c_id: "ref_id".into(),
                                c_url: "ref_url".into(),
                            }),
                        },
                        Elem {
                            json: "val".into(),
                            path: String::new(),
                            repeats: false,
                            required: false,
                            table: Some(1),
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::Choice(vec![prim("valString", "val_s", Prim::Str)]),
                        },
                        Elem {
                            json: "tags".into(),
                            path: String::new(),
                            repeats: true,
                            required: false,
                            table: Some(2),
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::Prim(PrimCol {
                                col: "v".into(),
                                prim: Prim::Str,
                                sort: None,
                                lexical: None,
                            }),
                        },
                        Elem {
                            json: "splitGrp".into(),
                            path: String::new(),
                            repeats: false,
                            required: false,
                            table: Some(3),
                            neg_lane: true,
                            binding: None,
                            kind: ElemKind::Group(1),
                        },
                        Elem {
                            json: "repGrp".into(),
                            path: String::new(),
                            repeats: true,
                            required: false,
                            table: Some(4),
                            neg_lane: true,
                            binding: None,
                            kind: ElemKind::Group(1),
                        },
                        Elem {
                            json: "spillOne".into(),
                            path: String::new(),
                            repeats: false,
                            required: false,
                            table: None,
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::Spill,
                        },
                        Elem {
                            json: "spillMany".into(),
                            path: String::new(),
                            repeats: true,
                            required: false,
                            table: None,
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::Spill,
                        },
                        Elem {
                            json: "embedded".into(),
                            path: String::new(),
                            repeats: false,
                            required: false,
                            table: None,
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::ResourceValue("emb".into()),
                        },
                        Elem {
                            json: "contained".into(),
                            path: String::new(),
                            repeats: true,
                            required: false,
                            table: None,
                            neg_lane: false,
                            binding: None,
                            kind: ElemKind::Contained,
                        },
                    ],
                },
                Node {
                    elems: vec![prim("code", "code", Prim::Str)],
                },
            ],
            search: Default::default(),
            path_bound: 0,
            value_sets: Vec::new(),
        };

        let to_in = |out: &crate::shred::ShredOut| -> ReconIn {
            let mut tables: Vec<Vec<InRow>> = vec![Vec::new(); rm.tables.len()];
            for r in &out.rows {
                let mut cols = HashMap::new();
                for (k, v) in &r.cols {
                    let s = match v {
                        SqlVal::Bool(b) => b.to_string(),
                        SqlVal::Int(n) => n.to_string(),
                        SqlVal::Num(s)
                        | SqlVal::Text(s)
                        | SqlVal::Ts(s)
                        | SqlVal::Date(s)
                        | SqlVal::Jsonb(s) => s.clone(),
                        SqlVal::Bytes(_) => continue,
                    };
                    cols.insert(k.clone(), s);
                }
                tables[r.table as usize].push(InRow {
                    ords: r.ords.clone(),
                    cols,
                });
            }
            ReconIn {
                tables,
                ext: out.ext.clone(),
                deep: out.deep.clone(),
                contained: out.contained.clone(),
            }
        };

        // Full roundtrip with all ElemKinds, extensions, modifierExtensions, contained, deep.
        let doc = json!({
            "resourceType": "Thing",
            "id": "t1",
            "extension": [{"url": "http://ex/1", "valueString": "v1"}],
            "modifierExtension": [{"url": "http://ex/m", "valueBoolean": true}],
            "s": "hi",
            "_s": {"id": "sid", "extension": [{"url": "http://ex/p", "valueString": "pv"}]},
            "b": false,
            "i": 42,
            "i64": "9000000000000",
            "dec": 3.50,
            "ref": "http://example.org/p",
            "valString": "chosen",
            "tags": ["a", null],
            "_tags": [null, {"id": "t2"}],
            "splitGrp": {"id": "sg", "code": "c1"},
            "repGrp": [{"code": "c2"}, {"code": "c3"}],
            "spillOne": {"k": "v"},
            "spillMany": [{"a": 1}, {"a": 2}],
            "embedded": {"resourceType": "Patient"},
            "contained": [{"resourceType": "Patient", "id": "c1"}]
        });
        let sh = shred(&rm, &doc).expect("shred");
        let mut rin = to_in(&sh);
        // Reverse contained order to verify sorting.
        rin.contained
            .push((2, json!({"resourceType": "Patient", "id": "c2"})));
        rin.contained.reverse();
        let got = reconstruct(&rm, &rin, sh.id.as_deref()).expect("reconstruct");
        assert_eq!(got["id"], "t1");
        assert_eq!(got["i64"], "9000000000000");
        assert_eq!(got["contained"][0]["id"], "c1");
        assert_eq!(got["contained"][1]["id"], "c2");

        // Absent choice/spill/contained + empty row in prim array + inline Choice & Group + relative RefStr.
        let minimal = shred(&rm, &json!({"resourceType": "Thing"})).unwrap();
        let mut min_in = to_in(&minimal);
        min_in.tables[0][0]
            .cols
            .insert("ref_type".into(), "Patient".into());
        min_in.tables[0][0].cols.insert("ref_id".into(), "9".into());
        min_in.tables[2].push(InRow {
            ords: vec![1],
            cols: HashMap::new(),
        });
        let min_out = reconstruct(&rm, &min_in, None).expect("minimal");
        assert_eq!(min_out["resourceType"], "Thing");
        assert_eq!(min_out["ref"], "Patient/9");

        // Inline Choice (table: None) and inline Group (table: None).
        let mut rm_inline = rm.clone();
        rm_inline.nodes[0].elems.push(Elem {
            json: "inChoice".into(),
            path: String::new(),
            repeats: false,
            required: false,
            table: None,
            neg_lane: false,
            binding: None,
            kind: ElemKind::Choice(vec![prim("inChoiceString", "in_cs", Prim::Str)]),
        });
        rm_inline.nodes[0].elems.push(Elem {
            json: "inGrp".into(),
            path: String::new(),
            repeats: false,
            required: false,
            table: None,
            neg_lane: false,
            binding: None,
            kind: ElemKind::Group(1),
        });
        let sh_in = shred(
            &rm_inline,
            &json!({"resourceType": "Thing", "inChoiceString": "ok", "inGrp": {"code": "g"}}),
        )
        .unwrap();
        let got_in = reconstruct(&rm_inline, &to_in(&sh_in), None).unwrap();
        assert_eq!(got_in["inChoiceString"], "ok");
        assert_eq!(got_in["inGrp"]["code"], "g");

        // Integrity errors:
        // 1. Missing base row.
        let empty = ReconIn {
            tables: vec![Vec::new(); rm.tables.len()],
            ..Default::default()
        };
        assert!(reconstruct(&rm, &empty, None).is_err());

        // 2. Duplicate ords.
        let mut dup = to_in(&minimal);
        dup.tables[0].push(InRow {
            ords: vec![],
            cols: HashMap::new(),
        });
        assert!(reconstruct(&rm, &dup, None).is_err());

        // 3. Malformed element-id ext row (ext_ord == 0, non-id).
        let mut bad_eid = to_in(&minimal);
        bad_eid.ext.push(ExtRow {
            path: "s".into(),
            ords: vec![],
            modifier: false,
            ext_ord: 0,
            url: None,
            leaf: "other".into(),
            val: LeafVal::Null,
        });
        assert!(reconstruct(&rm, &bad_eid, None).is_err());

        // 4. Unconsumed table row.
        let mut uncons_row = to_in(&minimal);
        uncons_row.tables[1].push(InRow {
            ords: vec![99],
            cols: HashMap::new(),
        });
        assert!(reconstruct(&rm, &uncons_row, None).is_err());

        // More entries than an ordinal can count.
        let mut many = to_in(&minimal);
        many.deep = (1..=i16::MAX)
            .map(|i| DeepRow {
                path: "spillMany".into(),
                ords: vec![i],
                leaf: "a".into(),
                val: LeafVal::Null,
            })
            .collect();
        let err = reconstruct(&rm, &many, None).unwrap_err().to_string();
        assert!(err.contains("spill ordinal overflow in spillMany"), "{err}");

        // 5. Unconsumed extension row.
        let mut uncons_ext = to_in(&minimal);
        uncons_ext.ext.push(ExtRow {
            path: "ghost".into(),
            ords: vec![],
            modifier: false,
            ext_ord: 1,
            url: Some("http://ex".into()),
            leaf: "valueString".into(),
            val: LeafVal::Str("x".into()),
        });
        assert!(reconstruct(&rm, &uncons_ext, None).is_err());

        // 6. Unconsumed deep row.
        let mut uncons_deep = to_in(&minimal);
        uncons_deep.deep.push(DeepRow {
            path: "ghost".into(),
            ords: vec![],
            leaf: "k".into(),
            val: LeafVal::Str("v".into()),
        });
        assert!(reconstruct(&rm, &uncons_deep, None).is_err());

        // 7. Modifier extension attached to primitive.
        let mut mod_prim = to_in(&minimal);
        mod_prim.ext.push(ExtRow {
            path: "s".into(),
            ords: vec![],
            modifier: true,
            ext_ord: 1,
            url: Some("http://ex".into()),
            leaf: "valueString".into(),
            val: LeafVal::Str("x".into()),
        });
        assert!(reconstruct(&rm, &mod_prim, None).is_err());

        // 8. Extension ordinal gap & non-object extension content.
        let mut ext_gap = to_in(&minimal);
        ext_gap.ext.push(ExtRow {
            path: "s".into(),
            ords: vec![],
            modifier: false,
            ext_ord: 2,
            url: Some("http://ex".into()),
            leaf: "valueString".into(),
            val: LeafVal::Str("x".into()),
        });
        assert!(reconstruct(&rm, &ext_gap, None).is_err());

        let mut ext_scalar = to_in(&minimal);
        ext_scalar.ext.push(ExtRow {
            path: "s".into(),
            ords: vec![],
            modifier: false,
            ext_ord: 1,
            url: Some("http://ex".into()),
            leaf: String::new(),
            val: LeafVal::Str("not-obj".into()),
        });
        assert!(reconstruct(&rm, &ext_scalar, None).is_err());

        // 9. Bad ResourceValue JSON, bad bool, bad int.
        let mut bad_json = to_in(&minimal);
        bad_json.tables[0][0]
            .cols
            .insert("emb".into(), "{not-json".into());
        assert!(reconstruct(&rm, &bad_json, None).is_err());

        assert!(prim_json(Prim::Bool, "maybe").is_err());
        assert!(prim_json(Prim::Int, "nope").is_err());
        assert_eq!(prim_json(Prim::Bool, "t").unwrap(), Value::Bool(true));
        assert_eq!(prim_json(Prim::Bool, "f").unwrap(), Value::Bool(false));
        assert_eq!(
            prim_json(Prim::Int64, "9").unwrap(),
            Value::String("9".into())
        );

        // Negative ordinal in repeating primitive array triggers integrity error.
        let mut neg_prim = to_in(&minimal);
        neg_prim.tables[2].push(InRow {
            ords: vec![-1],
            cols: HashMap::from([("v".into(), "x".into())]),
        });
        assert!(reconstruct(&rm, &neg_prim, None).is_err());

        // The same, with an extension on the same negative ordinal.
        neg_prim.ext.push(ExtRow {
            path: "tags".into(),
            ords: vec![-1],
            modifier: false,
            ext_ord: 0,
            url: None,
            leaf: "id".into(),
            val: LeafVal::Str("x".into()),
        });
        let err = reconstruct(&rm, &neg_prim, None).unwrap_err().to_string();
        assert!(err.contains("negative ordinal in tags"), "{err}");

        // Split Group row present with empty columns produces no empty object.
        let mut empty_split = to_in(&minimal);
        empty_split.tables[3].push(InRow {
            ords: vec![-1],
            cols: HashMap::new(),
        });
        let es_out = reconstruct(&rm, &empty_split, None).unwrap();
        assert!(es_out.get("splitGrp").is_none());
    }
}
