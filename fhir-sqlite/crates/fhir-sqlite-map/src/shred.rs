//! Shredding: one FHIR resource (JSON) → relational rows, driven by the map.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::error::ShredError;
use crate::model::{
    Binding, Bound, BoundSet, Elem, ElemKind, Lexical, Prim, PrimCol, RelMap, ResourceMap,
};
use crate::value::{LeafVal, ParsedRef, date_sort, datetime_sort, flatten, parse_reference};

/// A typed SQL value; every variant carries the exact image sent to (and read
/// back from) PostgreSQL as text with an explicit cast.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlVal {
    Bool(bool),
    Int(i64),
    /// numeric, lexical form.
    Num(String),
    Text(String),
    /// timestamptz sort image.
    Ts(String),
    /// date sort image.
    Date(String),
    Jsonb(String),
    /// Raw bytes. Today this is only the unbounded-string checksum adjunct
    /// (`U4a`), which is SHA-256's 32 bytes stored binary rather than as hex.
    ///
    /// Adding a value type obliges every store to bind it, and that is where
    /// **F-20** was found: booleans, integers and dates were dropped on one
    /// engine and panicked on two others because each store bound them
    /// separately and nothing tested the binding. `U4a` requires a driver
    /// round-trip test wherever this column is materialized, for that reason.
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct Row {
    pub table: u32,
    pub ords: Vec<i16>,
    pub cols: Vec<(String, SqlVal)>,
}

#[derive(Debug, Clone)]
pub struct ExtRow {
    /// Dotted JSON-name attach path ("" = resource level, "name.given", …).
    pub path: String,
    /// 1-based ordinals at each repeating crossing along `path`.
    pub ords: Vec<i16>,
    pub modifier: bool,
    /// 1-based index in the extension array; 0 is the element-id row.
    pub ext_ord: i16,
    pub url: Option<String>,
    pub leaf: String,
    pub val: LeafVal,
}

#[derive(Debug, Clone)]
pub struct DeepRow {
    pub path: String,
    pub ords: Vec<i16>,
    pub leaf: String,
    pub val: LeafVal,
}

#[derive(Debug)]
pub struct ShredOut {
    pub id: Option<String>,
    pub rows: Vec<Row>,
    pub ext: Vec<ExtRow>,
    pub deep: Vec<DeepRow>,
    pub contained: Vec<(i16, Value)>,
}

/// A required element (`Elem::required`, min cardinality ≥ 1) that is absent:
/// `V9.1`'s cardinality check, naming the path (`V9.3`, `R4.3`).
fn missing(jpath: &str, name: &str) -> ShredError {
    ShredError::at(jp(jpath, name), MISSING_REQUIRED)
}

/// The message of a [`ShredError::At`] raised for a missing required
/// element, so callers and tests can tell a cardinality refusal from a
/// malformed value without a new error variant every store would have to map.
pub const MISSING_REQUIRED: &str = "required element is missing (minimum cardinality 1, V9.1)";

/// A copy of `rm` that enforces no minimum cardinality — for checking the
/// round-trip fidelity of input that `V9.1` rightly refuses (published
/// examples that violate their own release, `R13.2`'s known exceptions).
/// Never used on a write path.
#[must_use]
pub fn without_required(rm: &ResourceMap) -> ResourceMap {
    fn clear(e: &mut Elem) {
        e.required = false;
        if let ElemKind::Choice(vs) = &mut e.kind {
            vs.iter_mut().for_each(clear);
        }
    }
    let mut rm = rm.clone();
    for n in &mut rm.nodes {
        n.elems.iter_mut().for_each(clear);
    }
    rm
}

/// A copy of `rm` that checks no `required` binding — for checking the
/// round-trip fidelity of input that `V9.4` rightly refuses (random codes in
/// a property test, published examples that use a code outside their own
/// release's value set). Never used on a write path.
#[must_use]
pub fn without_bindings(rm: &ResourceMap) -> ResourceMap {
    fn clear(e: &mut Elem) {
        e.binding = None;
        if let ElemKind::Choice(vs) = &mut e.kind {
            vs.iter_mut().for_each(clear);
        }
    }
    let mut rm = rm.clone();
    for n in &mut rm.nodes {
        n.elems.iter_mut().for_each(clear);
    }
    rm
}

/// The FHIR® `id` production, `[A-Za-z0-9\-\.]{1,64}` (R4.6).
#[must_use]
pub fn is_fhir_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

/// Shred a resource being written: every check of `V9.1`, the id syntax of
/// `db:R4.6`, the lexical rules of `V9.1a` and the `required` bindings of
/// `V9.4` apply.
pub fn shred(rm: &ResourceMap, v: &Value) -> Result<ShredOut, ShredError> {
    shred_with(rm, v, true)
}

/// Shred a resource being written against the full [`RelMap`], additionally
/// validating every `contained` resource (`V9.1`, `V9.1a`, **F-190**).
pub fn shred_in_map(map: &RelMap, rm: &ResourceMap, v: &Value) -> Result<ShredOut, ShredError> {
    let out = shred(rm, v)?;
    validate_contained(map, &out.contained)?;
    Ok(out)
}

/// Validate each contained resource in `contained` against `map` (`V9.1`,
/// `V9.1a`, **F-190**). Called on write by the stores; skipped by `upgrade`
/// (`shred_stored`) so already-stored rows are carried.
pub fn validate_contained(map: &RelMap, contained: &[(i16, Value)]) -> Result<(), ShredError> {
    for (i, (_, item)) in contained.iter().enumerate() {
        let prefix = format!("contained[{i}]");
        let Some(rt) = item.get("resourceType").and_then(Value::as_str) else {
            return Err(ShredError::at(
                format!("{prefix}.resourceType"),
                "missing or not a string",
            ));
        };
        // The installed map may hold only some of the release's types, and a
        // contained resource needs no table of its own, so one whose type is
        // not installed is checked against the release's bundled map.
        let crm = match map.resources.get(rt) {
            Some(crm) => crm,
            None => {
                let Some(release) = release_map(&map.fhir_version) else {
                    return Err(ShredError::at(
                        format!("{prefix}.resourceType"),
                        "not in the installed map, and this build has no bundled map \
                         of its release to check it",
                    ));
                };
                let Some(crm) = release.resources.get(rt) else {
                    return Err(ShredError::at(
                        format!("{prefix}.resourceType"),
                        "unknown resource type",
                    ));
                };
                crm
            }
        };
        // `dom-2`: what a contained resource contains is stored unchecked.
        if item.get("contained").is_some() {
            return Err(ShredError::at(
                format!("{prefix}.contained"),
                "a contained resource may not contain another (V9.1a)",
            ));
        }
        if let Err(err) = shred(crm, item) {
            return Err(match err {
                ShredError::At { path, msg } if path.is_empty() => ShredError::at(prefix, msg),
                ShredError::At { path, msg } => ShredError::at(format!("{prefix}.{path}"), msg),
                other => other,
            });
        }
    }
    Ok(())
}

/// The bundled map of the release that `fhir_version` names, decoded once per
/// process. `None` when the release has none or this build does not carry it.
fn release_map(fhir_version: &str) -> Option<&'static RelMap> {
    static R3: OnceLock<Option<RelMap>> = OnceLock::new();
    static R4: OnceLock<Option<RelMap>> = OnceLock::new();
    static R5: OnceLock<Option<RelMap>> = OnceLock::new();
    let (cell, release) = match fhir_version {
        v if v.starts_with("3.0.") => (&R3, "r3"),
        v if v.starts_with("4.0.") => (&R4, "r4"),
        v if v.starts_with("5.0.") => (&R5, "r5"),
        _ => return None,
    };
    cell.get_or_init(|| RelMap::bundled(release).ok()).as_ref()
}

/// Shred a resource that is already stored, to move it into a new schema
/// (`upgrade`). The checks that are enforced on write only, the id syntax
/// (`db:R4.6a`), the lexical rules (`V9.1a`) and the `required` bindings
/// (`V9.4a`), are skipped, so a row written before they existed is carried
/// rather than refused. Every other check still applies.
pub fn shred_stored(rm: &ResourceMap, v: &Value) -> Result<ShredOut, ShredError> {
    shred_with(rm, v, false)
}

fn shred_with(rm: &ResourceMap, v: &Value, on_write: bool) -> Result<ShredOut, ShredError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ShredError::at("", "resource must be a JSON object"))?;
    let rt = obj
        .get("resourceType")
        .and_then(Value::as_str)
        .ok_or_else(|| ShredError::at("resourceType", "missing or not a string"))?;
    if rt != rm.name {
        return Err(ShredError::at(
            "resourceType",
            format!("expected {:?}", rm.name),
        ));
    }
    let mut sh = Sh {
        rm,
        rows: Vec::new(),
        idx: HashMap::new(),
        ext: Vec::new(),
        deep: Vec::new(),
        contained: Vec::new(),
        id: None,
        on_write,
    };
    sh.walk_obj(rm.root, obj, 0, &[], "", true)?;
    fill_norm_cols(rm, &mut sh.rows);
    // U3: derived, written here, never read back by reconstruct.
    fill_adjunct_cols(rm, &mut sh.rows);
    // U12a: the map's declared capacity limit on attach paths. `0` is a
    // pre-`U12a` asset — no check, matching the unbounded columns such a
    // schema has. Refusal, never truncation: a truncated path would
    // reconstruct the wrong resource shape (L4).
    if rm.path_bound > 0 {
        let bound = crate::model::index(rm.path_bound);
        let over = sh
            .ext
            .iter()
            .map(|e| e.path.as_str())
            .chain(sh.deep.iter().map(|d| d.path.as_str()))
            .find(|p| p.len() > bound);
        if let Some(p) = over {
            return Err(ShredError::at(
                p,
                format!(
                    "attach path is {} characters, over this map's declared \
                     capacity of {bound} (U12a): the resource nests deeper \
                     than the schema was sized for",
                    p.len()
                ),
            ));
        }
    }
    Ok(ShredOut {
        id: sh.id,
        rows: sh.rows,
        ext: sh.ext,
        deep: sh.deep,
        contained: sh.contained,
    })
}

/// Fill each table's folded search columns (P6.6) from the values just
/// written. A row that never set the source column gets no folded value, so
/// the folded column stays NULL alongside it rather than becoming an empty
/// string that would match a prefix search for "".
fn fill_norm_cols(rm: &ResourceMap, rows: &mut [Row]) {
    for row in rows {
        let pairs = &rm.tables[crate::model::index(row.table)].norm_cols;
        if pairs.is_empty() {
            continue;
        }
        let mut add: Vec<(String, SqlVal)> = Vec::new();
        for (src, dst) in pairs {
            if let Some((_, SqlVal::Text(v))) = row.cols.iter().find(|(c, _)| c == src) {
                add.push((dst.clone(), SqlVal::Text(crate::fold::fold(v))));
            }
        }
        row.cols.extend(add);
    }
}

/// Fill each table's unbounded-string adjuncts (`U1`, `U3`) from the values
/// just written.
///
/// Empty on the four ports whose `ddl::TEXT_ADJUNCTS` is false, because their
/// maps carry no `adjunct_cols` at all (`U9`) — the loop costs one `is_empty`
/// per row there.
///
/// Both columns are written together (`U2`), and only where the source column
/// was actually set: a row that never wrote the source gets neither adjunct,
/// exactly as `fill_norm_cols` leaves the folded column NULL rather than an
/// empty string that would match a prefix search for "".
///
/// `U3` makes these derived: they are not part of the resource, so they must
/// not affect `R4.2` round-trip fidelity and must not enter `M3.16`'s
/// hash-chain pre-image. Both hold by construction here — `reconstruct` walks
/// the map's elements and never sees a derived column, and the chain
/// pre-image is built from canonical JSON of the resource, not from rows.
fn fill_adjunct_cols(rm: &ResourceMap, rows: &mut [Row]) {
    for row in rows {
        let adjuncts = &rm.tables[crate::model::index(row.table)].adjunct_cols;
        if adjuncts.is_empty() {
            continue;
        }
        let mut add: Vec<(String, SqlVal)> = Vec::new();
        for a in adjuncts {
            let Some((_, SqlVal::Text(v))) = row.cols.iter().find(|(c, _)| c == &a.source) else {
                continue;
            };
            // U2b: fill what the map says exists, never a fixed pair. A column
            // searched only for equality has no bounded adjunct to fill, and
            // writing one would create a column no query ever reads.
            if let Some(idx) = &a.bounded {
                // U5: the folded form, truncated by characters. ADJUNCT_BOUND
                // matches what `ddl::col_sql` declares.
                let folded = crate::fold::bounded(v, ADJUNCT_BOUND);
                add.push((idx.clone(), SqlVal::Text(folded)));
            }
            if let Some(dig) = &a.digest {
                // U4/U4a: SHA-256 over the whole value, computed in Rust,
                // carried as its 32 raw bytes rather than as hex text.
                let d = crate::fold::digest(v).to_vec();
                add.push((dig.clone(), SqlVal::Bytes(d)));
            }
        }
        row.cols.extend(add);
    }
}

/// Characters kept in the bounded adjunct (`U1`, `U10`).
///
/// Must equal the width `ddl::col_sql` gives `ColTy::TextIdx`. A shredder that
/// wrote more than the column holds would be truncated by the engine — silently
/// on some — and the two ports that materialize adjuncts both declare 450.
const ADJUNCT_BOUND: usize = 450;

struct Sh<'a> {
    rm: &'a ResourceMap,
    rows: Vec<Row>,
    idx: HashMap<(u32, Vec<i16>), usize>,
    ext: Vec<ExtRow>,
    deep: Vec<DeepRow>,
    contained: Vec<(i16, Value)>,
    id: Option<String>,
    /// A write, not an `upgrade` re-shred: the write-only checks apply.
    on_write: bool,
}

fn jp(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else {
        format!("{prefix}.{seg}")
    }
}

/// Byte length of the `{d1,d2,…}` ordinal image (`M3.4b`), or `None` on
/// `usize` overflow.
#[must_use]
pub fn ords_byte_len(ords: &[i16]) -> Option<usize> {
    fn dec_len(n: i16) -> usize {
        match n {
            ..=-10_000 => 6,
            -9_999..=-1_000 => 5,
            -999..=-100 => 4,
            -99..=-10 => 3,
            -9..=-1 => 2,
            0..=9 => 1,
            10..=99 => 2,
            100..=999 => 3,
            1_000..=9_999 => 4,
            10_000.. => 5,
        }
    }
    let Some((&first, rest)) = ords.split_first() else {
        return Some(2);
    };
    let mut len = 2_usize.checked_add(dec_len(first))?;
    for &o in rest {
        len = len.checked_add(1)?.checked_add(dec_len(o))?;
    }
    Some(len)
}

fn check_ords_bound(
    resource: &str,
    path: &str,
    ords: &[i16],
    max_bytes: Option<usize>,
) -> Result<(), ShredError> {
    let Some(bound) = max_bytes else {
        return Ok(());
    };
    // A length too big to count is over any bound.
    let bytes = ords_byte_len(ords).unwrap_or(usize::MAX);
    if bytes <= bound {
        return Ok(());
    }
    Err(ShredError::at(
        path,
        format!(
            "ordinal path for {resource} is {bytes} bytes, over this schema's \
             {bound}-byte column capacity (M3.4a)"
        ),
    ))
}

impl<'a> Sh<'a> {
    fn push_ord(
        &self,
        ords: &[i16],
        i: usize,
        neg: bool,
        path: &str,
    ) -> Result<Vec<i16>, ShredError> {
        let o: i16 = i16::try_from(i).map_err(|_| ShredError::at(path, "array too long"))?;
        let signed = if neg {
            o.checked_neg()
                .ok_or_else(|| ShredError::at(path, "array too long"))?
        } else {
            o
        };
        let mut v = ords.to_vec();
        v.push(signed);
        check_ords_bound(&self.rm.name, path, &v, crate::ddl::ORDS_MAX_BYTES)?;
        Ok(v)
    }

    fn ensure_row(&mut self, table: u32, ords: &[i16]) -> usize {
        let key = (table, ords.to_vec());
        if let Some(&i) = self.idx.get(&key) {
            return i;
        }
        self.rows.push(Row {
            table,
            ords: ords.to_vec(),
            cols: Vec::new(),
        });
        let i = self.rows.len() - 1;
        self.idx.insert(key, i);
        i
    }

    fn put(&mut self, table: u32, ords: &[i16], col: &str, val: SqlVal) {
        let i = self.ensure_row(table, ords);
        self.rows[i].cols.push((col.to_string(), val));
    }

    fn walk_obj(
        &mut self,
        node: u32,
        obj: &Map<String, Value>,
        table: u32,
        ords: &[i16],
        jpath: &str,
        root: bool,
    ) -> Result<(), ShredError> {
        self.ensure_row(table, ords);
        let mut consumed: HashSet<&str> = HashSet::new();

        if root {
            consumed.insert("resourceType");
            if let Some(idv) = obj.get("id") {
                let s = idv
                    .as_str()
                    .ok_or_else(|| ShredError::at("id", "resource id must be a string"))?;
                if self.on_write && !is_fhir_id(s) {
                    // R4.6: never a stored row. The value is not echoed.
                    return Err(ShredError::at(
                        "id",
                        "resource id must match [A-Za-z0-9-.]{1,64} (R4.6)",
                    ));
                }
                self.id = Some(s.to_string());
                consumed.insert("id");
            }
        } else if let Some(idv) = obj.get("id") {
            let s = idv
                .as_str()
                .ok_or_else(|| ShredError::at(jp(jpath, "id"), "element id must be a string"))?;
            self.ext.push(ExtRow {
                path: jpath.to_string(),
                ords: ords.to_vec(),
                modifier: false,
                ext_ord: 0,
                url: None,
                leaf: "id".to_string(),
                val: LeafVal::Str(s.to_string()),
            });
            consumed.insert("id");
        }
        if let Some(v) = obj.get("extension") {
            self.ext_array(v, jpath, ords, false)?;
            consumed.insert("extension");
        }
        if let Some(v) = obj.get("modifierExtension") {
            self.ext_array(v, jpath, ords, true)?;
            consumed.insert("modifierExtension");
        }

        // `rm` is a shared reference with the walker's lifetime, so holding
        // element borrows across &mut self calls is fine.
        // Skip per-element `format!("_{}", ...)` allocations when this object
        // carries no primitive-extension sibling keys at all (the common case).
        let has_pext = obj.keys().any(|k| k.starts_with('_'));
        let rm = self.rm;
        for elem in &rm.node(node).elems {
            self.handle_elem(elem, obj, table, ords, jpath, has_pext, &mut consumed)?;
        }

        for key in obj.keys() {
            if !consumed.contains(key.as_str()) {
                return Err(ShredError::at(
                    jp(jpath, key),
                    "unknown element for this FHIR version",
                ));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_elem<'k>(
        &mut self,
        elem: &'k Elem,
        obj: &'k Map<String, Value>,
        table: u32,
        ords: &[i16],
        jpath: &str,
        has_pext: bool,
        consumed: &mut HashSet<&'k str>,
    ) -> Result<(), ShredError> {
        if let ElemKind::Choice(variants) = &elem.kind {
            let mut found: Option<&Elem> = None;
            for var in variants {
                let has = obj.contains_key(&var.json)
                    || (has_pext && obj.contains_key(&format!("_{}", var.json)));
                if has {
                    if let Some(prev) = found {
                        return Err(ShredError::at(
                            jp(jpath, &var.json),
                            format!("choice element also present as {:?}", prev.json),
                        ));
                    }
                    found = Some(var);
                }
            }
            let Some(var) = found else {
                return if elem.required {
                    Err(missing(jpath, &format!("{}[x]", elem.json)))
                } else {
                    Ok(())
                };
            };
            // A force-split choice owns a table; its variants' columns live
            // in that table's row.
            let (t, o): (u32, Vec<i16>) = match elem.table {
                Some(t) => {
                    let cpath = jp(jpath, &var.json);
                    let o = self.push_ord(ords, 1, false, &cpath)?;
                    self.ensure_row(t, &o);
                    (t, o)
                }
                None => (table, ords.to_vec()),
            };
            return self.handle_elem(var, obj, t, &o, jpath, has_pext, consumed);
        }

        let v = obj.get(&elem.json);
        let pext_key;
        let pext = if has_pext {
            pext_key = format!("_{}", elem.json);
            obj.get(pext_key.as_str())
        } else {
            pext_key = String::new();
            None
        };
        if v.is_none() && pext.is_none() {
            return if elem.required {
                Err(missing(jpath, &elem.json))
            } else {
                Ok(())
            };
        }
        if v.is_some() {
            let (k, _) = obj
                .get_key_value(elem.json.as_str())
                .expect("checked present");
            consumed.insert(k.as_str());
        }
        if pext.is_some() {
            // Mark the `_name` key consumed; we must find the owned key in
            // the map to insert a borrowed &str with the right lifetime.
            let (k, _) = obj
                .get_key_value(pext_key.as_str())
                .expect("checked present");
            consumed.insert(k.as_str());
        }
        let epath = jp(jpath, &elem.json);

        match &elem.kind {
            ElemKind::Choice(_) => unreachable!("handled above"),
            ElemKind::Prim(pc) => {
                if elem.repeats {
                    let t = elem.table.expect("repeating prim has a table");
                    self.prim_array(pc, elem.binding, v, pext, t, ords, &epath)?;
                } else {
                    if let Some(v) = v {
                        let (val, sort) = prim_val(pc.prim, v, &epath)?;
                        self.check_code(elem.binding, v, &epath)?;
                        self.check_lexical(pc, v, &epath)?;
                        self.put(table, ords, &pc.col, val);
                        if let (Some(sc), Some(sv)) = (&pc.sort, sort) {
                            self.put(table, ords, sc, sv);
                        }
                    }
                    if let Some(p) = pext {
                        self.prim_ext(p, &epath, ords)?;
                    }
                }
            }
            ElemKind::RefStr(rc) => {
                if let Some(v) = v {
                    let s = v
                        .as_str()
                        .ok_or_else(|| ShredError::at(&epath, "reference must be a string"))?;
                    match parse_reference(s) {
                        ParsedRef::Relative { rtype, rid } => {
                            self.put(table, ords, &rc.c_type, SqlVal::Text(rtype));
                            self.put(table, ords, &rc.c_id, SqlVal::Text(rid));
                        }
                        ParsedRef::Other(u) => {
                            self.put(table, ords, &rc.c_url, SqlVal::Text(u));
                        }
                    }
                }
                if let Some(p) = pext {
                    self.prim_ext(p, &epath, ords)?;
                }
            }
            ElemKind::Group(child) => {
                if pext.is_some() {
                    return Err(ShredError::at(
                        &epath,
                        "primitive-extension form on a complex element",
                    ));
                }
                let child = *child;
                let v = v.expect("checked present");
                if elem.repeats {
                    let t = elem.table.expect("repeating group has a table");
                    let arr = v
                        .as_array()
                        .ok_or_else(|| ShredError::at(&epath, "expected an array"))?;
                    if arr.is_empty() {
                        return Err(ShredError::at(&epath, "empty array"));
                    }
                    for (i, item) in arr.iter().enumerate() {
                        let o = self.push_ord(ords, i + 1, elem.neg_lane, &epath)?;
                        let m = item
                            .as_object()
                            .ok_or_else(|| ShredError::at(&epath, "expected objects"))?;
                        if m.is_empty() {
                            return Err(ShredError::at(&epath, "empty object"));
                        }
                        self.walk_obj(child, m, t, &o, &epath, false)?;
                        self.check_coded(elem.binding, m, &epath)?;
                    }
                } else {
                    let m = v
                        .as_object()
                        .ok_or_else(|| ShredError::at(&epath, "expected an object"))?;
                    if m.is_empty() {
                        return Err(ShredError::at(&epath, "empty object"));
                    }
                    match elem.table {
                        Some(t) => {
                            let o = self.push_ord(ords, 1, elem.neg_lane, &epath)?;
                            self.walk_obj(child, m, t, &o, &epath, false)?;
                        }
                        None => self.walk_obj(child, m, table, ords, &epath, false)?,
                    }
                    self.check_coded(elem.binding, m, &epath)?;
                }
            }
            ElemKind::Spill => {
                if pext.is_some() {
                    return Err(ShredError::at(
                        &epath,
                        "primitive-extension form on a complex element",
                    ));
                }
                let v = v.expect("checked present");
                if elem.repeats {
                    let arr = v
                        .as_array()
                        .ok_or_else(|| ShredError::at(&epath, "expected an array"))?;
                    if arr.is_empty() {
                        return Err(ShredError::at(&epath, "empty array"));
                    }
                    for (i, item) in arr.iter().enumerate() {
                        let o = self.push_ord(ords, i + 1, false, &epath)?;
                        for (leaf, val) in flatten(item, &epath, None)? {
                            self.deep.push(DeepRow {
                                path: epath.clone(),
                                ords: o.clone(),
                                leaf,
                                val,
                            });
                        }
                    }
                } else {
                    for (leaf, val) in flatten(v, &epath, None)? {
                        self.deep.push(DeepRow {
                            path: epath.clone(),
                            ords: ords.to_vec(),
                            leaf,
                            val,
                        });
                    }
                }
            }
            ElemKind::ResourceValue(col) => {
                if pext.is_some() {
                    return Err(ShredError::at(
                        &epath,
                        "primitive-extension form on a resource element",
                    ));
                }
                let v = v.expect("checked present");
                if !v.is_object() {
                    return Err(ShredError::at(&epath, "expected a resource object"));
                }
                let s =
                    serde_json::to_string(v).map_err(|e| ShredError::at(&epath, e.to_string()))?;
                self.put(table, ords, col, SqlVal::Jsonb(s));
            }
            ElemKind::Contained => {
                if pext.is_some() {
                    return Err(ShredError::at(
                        &epath,
                        "primitive-extension form on contained",
                    ));
                }
                let v = v.expect("checked present");
                let arr = v
                    .as_array()
                    .ok_or_else(|| ShredError::at(&epath, "expected an array"))?;
                if arr.is_empty() {
                    return Err(ShredError::at(&epath, "empty array"));
                }
                for (i, item) in arr.iter().enumerate() {
                    if !item.is_object() {
                        return Err(ShredError::at(&epath, "expected resource objects"));
                    }
                    let o = i16::try_from(i + 1)
                        .map_err(|_| ShredError::at(&epath, "array too long"))?;
                    self.contained.push((o, item.clone()));
                }
            }
        }
        Ok(())
    }

    /// `V9.1a`: a written primitive must be in its type's lexical space, and an
    /// `integer` or `integer64` must be spelled as its column gives it back
    /// (`db:R4.2`).
    /// The value is not echoed.
    fn check_lexical(&self, pc: &PrimCol, v: &Value, path: &str) -> Result<(), ShredError> {
        if !self.on_write {
            return Ok(());
        }
        if pc.prim == Prim::Int64
            && let Some(s) = v.as_str()
            && !s.parse::<i64>().is_ok_and(|n| n.to_string() == s)
        {
            return Err(ShredError::at(
                path,
                "integer64 must have no leading zero, plus sign or negative zero (V9.1a)",
            ));
        }
        // Its column would give back `0`.
        if pc.prim == Prim::Int && matches!(v, Value::Number(n) if n.to_string() == "-0") {
            return Err(ShredError::at(path, "not a valid integer (V9.1a)"));
        }
        let Some(kind) = pc.lexical else {
            return Ok(());
        };
        let ok = match v {
            Value::String(s) => kind.accepts(s),
            // Its digits as written.
            Value::Number(n) => kind.accepts(&n.to_string()),
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            Err(ShredError::at(
                path,
                format!("not a valid {} (V9.1a)", kind.fhir_type()),
            ))
        }
    }

    /// `V9.4`: a `code` primitive bound `required` must be in its set.
    /// The value is not echoed; the set's URL is named instead.
    fn check_code(
        &self,
        binding: Option<Binding>,
        v: &Value,
        path: &str,
    ) -> Result<(), ShredError> {
        let Some(set) = self.bound_set(binding, Bound::Code) else {
            return Ok(());
        };
        match v.as_str() {
            Some(code) if set.contains(None, code) => Ok(()),
            _ => Err(ShredError::at(
                path,
                format!("code is not in the required value set {} (V9.4)", set.url),
            )),
        }
    }

    /// `V9.4`: a `Coding` bound `required` must name a code in its set, and
    /// a `CodeableConcept` with codings must have at least one that does.
    fn check_coded(
        &self,
        binding: Option<Binding>,
        m: &Map<String, Value>,
        path: &str,
    ) -> Result<(), ShredError> {
        let Some(b) = binding else {
            return Ok(());
        };
        let Some(set) = self.bound_set(binding, b.on) else {
            return Ok(());
        };
        let in_set = |c: &Map<String, Value>| {
            let system = c.get("system").and_then(Value::as_str);
            c.get("code")
                .and_then(Value::as_str)
                .is_some_and(|code| set.contains(system, code))
        };
        let ok = match b.on {
            Bound::Code => true,
            // A Coding with no code (display or extensions only) names
            // nothing to check.
            Bound::Coding => m.get("code").is_none() || in_set(m),
            Bound::CodeableConcept => match m.get("coding").and_then(Value::as_array) {
                Some(cs) if !cs.is_empty() => cs.iter().filter_map(Value::as_object).any(in_set),
                _ => true,
            },
        };
        if ok {
            Ok(())
        } else {
            Err(ShredError::at(
                path,
                format!("no code in the required value set {} (V9.4)", set.url),
            ))
        }
    }

    /// The set a binding names, when this is a write and the binding is on
    /// `on`. A binding index past the map's sets is a corrupt map, and is
    /// treated as no binding rather than a panic.
    fn bound_set(&self, binding: Option<Binding>, on: Bound) -> Option<&'a BoundSet> {
        let b = binding.filter(|b| self.on_write && b.on == on)?;
        self.rm.value_sets.get(crate::model::index(b.set))
    }

    /// A repeating primitive: parallel `name` / `_name` arrays.
    #[allow(clippy::too_many_arguments)]
    fn prim_array(
        &mut self,
        pc: &PrimCol,
        binding: Option<Binding>,
        v: Option<&Value>,
        pext: Option<&Value>,
        t: u32,
        ords: &[i16],
        epath: &str,
    ) -> Result<(), ShredError> {
        let empty: Vec<Value> = Vec::new();
        let arr = match v {
            Some(v) => v
                .as_array()
                .ok_or_else(|| ShredError::at(epath, "expected an array"))?,
            None => &empty,
        };
        let parr = match pext {
            Some(p) => p
                .as_array()
                .ok_or_else(|| ShredError::at(epath, "expected an array of extension objects"))?,
            None => &empty,
        };
        let len = arr.len().max(parr.len());
        if len == 0 {
            return Err(ShredError::at(epath, "empty array"));
        }
        for i in 0..len {
            let o = self.push_ord(ords, i + 1, false, epath)?;
            let item = arr.get(i).unwrap_or(&Value::Null);
            let pitem = parr.get(i).unwrap_or(&Value::Null);
            if item.is_null() && pitem.is_null() {
                return Err(ShredError::at(
                    epath,
                    format!("array entry {i} is null with no extension"),
                ));
            }
            if !item.is_null() {
                let (val, sort) = prim_val(pc.prim, item, epath)?;
                self.check_code(binding, item, epath)?;
                self.check_lexical(pc, item, epath)?;
                self.put(t, &o, &pc.col, val);
                if let (Some(sc), Some(sv)) = (&pc.sort, sort) {
                    self.put(t, &o, sc, sv);
                }
            }
            if !pitem.is_null() {
                self.prim_ext(pitem, epath, &o)?;
            }
        }
        Ok(())
    }

    /// A primitive-extension object: `{"id": …, "extension": […]}` attached
    /// at (path, ords).
    fn prim_ext(&mut self, p: &Value, path: &str, ords: &[i16]) -> Result<(), ShredError> {
        let m = p
            .as_object()
            .ok_or_else(|| ShredError::at(path, "primitive extension must be an object"))?;
        if m.is_empty() {
            return Err(ShredError::at(path, "empty primitive extension object"));
        }
        for key in m.keys() {
            if key != "id" && key != "extension" {
                return Err(ShredError::at(
                    path,
                    format!("unexpected key {key:?} in primitive extension"),
                ));
            }
        }
        if let Some(idv) = m.get("id") {
            let s = idv
                .as_str()
                .ok_or_else(|| ShredError::at(path, "element id must be a string"))?;
            self.ext.push(ExtRow {
                path: path.to_string(),
                ords: ords.to_vec(),
                modifier: false,
                ext_ord: 0,
                url: None,
                leaf: "id".to_string(),
                val: LeafVal::Str(s.to_string()),
            });
        }
        if let Some(v) = m.get("extension") {
            self.ext_array(v, path, ords, false)?;
        }
        Ok(())
    }

    fn ext_array(
        &mut self,
        v: &Value,
        path: &str,
        ords: &[i16],
        modifier: bool,
    ) -> Result<(), ShredError> {
        let arr = v
            .as_array()
            .ok_or_else(|| ShredError::at(path, "extension must be an array"))?;
        if arr.is_empty() {
            return Err(ShredError::at(path, "empty extension array"));
        }
        for (i, item) in arr.iter().enumerate() {
            let m = item
                .as_object()
                .ok_or_else(|| ShredError::at(path, "extension entries must be objects"))?;
            let url = m
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| ShredError::at(path, "extension without a url"))?;
            if self.on_write {
                let ext_path = if path.is_empty() {
                    if modifier {
                        format!("modifierExtension[{i}]")
                    } else {
                        format!("extension[{i}]")
                    }
                } else if modifier {
                    format!("{path}.modifierExtension[{i}]")
                } else {
                    format!("{path}.extension[{i}]")
                };
                check_extension_obj(m, url, &ext_path)?;
            }
            let ext_ord = i16::try_from(i + 1)
                .map_err(|_| ShredError::at(path, "extension array too long"))?;
            for (leaf, val) in flatten(item, path, Some("url"))? {
                self.ext.push(ExtRow {
                    path: path.to_string(),
                    ords: ords.to_vec(),
                    modifier,
                    ext_ord,
                    url: Some(url.to_string()),
                    leaf,
                    val,
                });
            }
        }
        Ok(())
    }
}

/// Apply `V9.1a` lexical rules inside an extension object on write (**F-190**):
/// `url` is a FHIR `uri`, primitive `value[x]` fields are checked against their
/// FHIR primitive type, and nested `extension` arrays are checked recursively.
fn check_extension_obj(
    m: &Map<String, Value>,
    url: &str,
    ext_path: &str,
) -> Result<(), ShredError> {
    if !Lexical::Uri.accepts(url) {
        return Err(ShredError::at(
            format!("{ext_path}.url"),
            "not a valid uri (V9.1a)",
        ));
    }
    for (key, val) in m {
        if key == "extension" {
            let Some(nested) = val.as_array() else {
                return Err(ShredError::at(
                    format!("{ext_path}.extension"),
                    "not an array (V9.1a)",
                ));
            };
            for (j, sub) in nested.iter().enumerate() {
                let Some(sub_m) = sub.as_object() else {
                    return Err(ShredError::at(
                        format!("{ext_path}.extension[{j}]"),
                        "not an object (V9.1a)",
                    ));
                };
                let Some(sub_url) = sub_m.get("url").and_then(Value::as_str) else {
                    return Err(ShredError::at(
                        format!("{ext_path}.extension[{j}]"),
                        "extension without a url",
                    ));
                };
                check_extension_obj(sub_m, sub_url, &format!("{ext_path}.extension[{j}]"))?;
            }
            continue;
        }
        if let Some((prim, lexical)) = ext_value_prim(key) {
            let vp = format!("{ext_path}.{key}");
            check_prim_value(prim, lexical, val, &vp)?;
        }
    }
    Ok(())
}

/// Map an extension's `value<Type>` key to its `(Prim, Option<Lexical>)` for
/// write-time lexical checking (`V9.1a`). Returns `None` for non-primitive
/// `value[x]` types and for `valueString`/`valueMarkdown` (`V9.1c`).
fn ext_value_prim(key: &str) -> Option<(Prim, Option<Lexical>)> {
    Some(match key {
        "valueBoolean" => (Prim::Bool, None),
        "valueInteger" => (Prim::Int, None),
        "valuePositiveInt" => (Prim::Int, Some(Lexical::PositiveInt)),
        "valueUnsignedInt" => (Prim::Int, Some(Lexical::UnsignedInt)),
        "valueInteger64" => (Prim::Int64, None),
        "valueDecimal" => (Prim::Decimal, None),
        "valueDate" => (Prim::Date, None),
        "valueDateTime" => (Prim::DateTime, None),
        "valueInstant" => (Prim::Instant, Some(Lexical::Instant)),
        "valueTime" => (Prim::Time, Some(Lexical::Time)),
        "valueUri" | "valueUrl" | "valueCanonical" => (Prim::Str, Some(Lexical::Uri)),
        "valueOid" => (Prim::Str, Some(Lexical::Oid)),
        "valueUuid" => (Prim::Str, Some(Lexical::Uuid)),
        "valueCode" => (Prim::Str, Some(Lexical::Code)),
        "valueId" => (Prim::Str, Some(Lexical::Id)),
        "valueBase64Binary" => (Prim::Str, Some(Lexical::Base64Binary)),
        _ => return None,
    })
}

/// Check both the base [`Prim`] parser and any [`Lexical`] rule on a primitive
/// value (used for extension `value[x]` fields on write, `V9.1a`).
fn check_prim_value(
    prim: Prim,
    lexical: Option<Lexical>,
    v: &Value,
    path: &str,
) -> Result<(), ShredError> {
    prim_val(prim, v, path).map_err(|e| match e {
        ShredError::At { path, msg } => ShredError::at(path, format!("{msg} (V9.1a)")),
        other => other,
    })?;
    if prim == Prim::Int64
        && let Some(s) = v.as_str()
        && !s.parse::<i64>().is_ok_and(|n| n.to_string() == s)
    {
        return Err(ShredError::at(
            path,
            "integer64 must have no leading zero, plus sign or negative zero (V9.1a)",
        ));
    }
    if prim == Prim::Int && matches!(v, Value::Number(n) if n.to_string() == "-0") {
        return Err(ShredError::at(path, "not a valid integer (V9.1a)"));
    }
    if let Some(kind) = lexical {
        let ok = match v {
            Value::String(s) => kind.accepts(s),
            Value::Number(n) => kind.accepts(&n.to_string()),
            _ => false,
        };
        if !ok {
            return Err(ShredError::at(
                path,
                format!("not a valid {} (V9.1a)", kind.fhir_type()),
            ));
        }
    }
    Ok(())
}

/// Validate one primitive JSON value and produce its column image plus an
/// optional derived sort image.
fn prim_val(prim: Prim, v: &Value, path: &str) -> Result<(SqlVal, Option<SqlVal>), ShredError> {
    match prim {
        Prim::Bool => v
            .as_bool()
            .map(|b| (SqlVal::Bool(b), None))
            .ok_or_else(|| ShredError::at(path, "expected a boolean")),
        Prim::Int => {
            let n = v
                .as_i64()
                .ok_or_else(|| ShredError::at(path, "expected an integer"))?;
            if i32::try_from(n).is_err() {
                return Err(ShredError::at(path, "integer out of 32-bit range"));
            }
            Ok((SqlVal::Int(n), None))
        }
        Prim::Int64 => {
            let s = v
                .as_str()
                .ok_or_else(|| ShredError::at(path, "integer64 must be a JSON string"))?;
            let n: i64 = s
                .parse()
                .map_err(|_| ShredError::at(path, "invalid integer64"))?;
            Ok((SqlVal::Int(n), None))
        }
        Prim::Decimal => match v {
            Value::Number(n) => Ok((SqlVal::Num(n.to_string()), None)),
            _ => Err(ShredError::at(path, "expected a decimal number")),
        },
        Prim::Date => {
            let s = as_str(v, path)?;
            // Do not echo the submitted value in the error (`T11.7` / `A7.11`):
            // malformed date fields may carry PHI.
            let sort = date_sort(s).ok_or_else(|| ShredError::at(path, "invalid date"))?;
            Ok((SqlVal::Text(s.to_string()), Some(SqlVal::Date(sort))))
        }
        Prim::DateTime | Prim::Instant => {
            let s = as_str(v, path)?;
            let sort = datetime_sort(s).ok_or_else(|| ShredError::at(path, "invalid dateTime"))?;
            Ok((SqlVal::Text(s.to_string()), Some(SqlVal::Ts(sort))))
        }
        Prim::Time | Prim::Str => {
            let s = as_str(v, path)?;
            Ok((SqlVal::Text(s.to_string()), None))
        }
    }
}

fn as_str<'v>(v: &'v Value, path: &str) -> Result<&'v str, ShredError> {
    v.as_str()
        .ok_or_else(|| ShredError::at(path, "expected a string"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjuncts, ColTy, Column, Lexical, Node, RefCols, Table, TableKind};
    use serde_json::json;

    /// The installed map may hold only some types; a contained resource needs
    /// no table, so it is checked against the release's bundled map.
    #[test]
    fn a_contained_type_that_is_not_installed_is_checked_not_refused() {
        let mut map = RelMap::bundled("r5").expect("bundled r5 map");
        map.resources.retain(|name, _| name == "Patient");
        let rm = map.resources["Patient"].clone();
        let with = |contained: Value| json!({"resourceType": "Patient", "id": "p", "contained": [contained]});

        let organization = json!({"resourceType": "Organization", "id": "o", "name": "Ward 4"});
        let out = shred_in_map(&map, &rm, &with(organization));
        assert!(out.is_ok(), "{out:?}");

        let observation = json!({"resourceType": "Observation", "id": "o", "status": "no-such",
            "code": {"text": "x"}});
        let (path, _) = refused_at(shred_in_map(&map, &rm, &with(observation)));
        assert_eq!(path, "contained[0].status");

        let unknown = json!({"resourceType": "NoSuchType", "id": "o"});
        let (path, msg) = refused_at(shred_in_map(&map, &rm, &with(unknown)));
        assert_eq!(path, "contained[0].resourceType");
        assert_eq!(msg, "unknown resource type");
    }

    /// The path and message of a refusal, which must name a path.
    fn refused_at<T: std::fmt::Debug>(result: Result<T, ShredError>) -> (String, String) {
        let Err(ShredError::At { path, msg }) = result else {
            panic!("expected ShredError::At, got {result:?}")
        };
        (path, msg)
    }

    fn prim_elem(json: &str, col: &str, prim: Prim, sort: Option<&str>) -> Elem {
        Elem {
            json: json.into(),
            path: String::new(),
            repeats: false,
            required: false,
            table: None,
            neg_lane: false,
            binding: None,
            kind: ElemKind::Prim(PrimCol {
                col: col.into(),
                prim,
                sort: sort.map(str::to_string),
                lexical: None,
            }),
        }
    }

    fn synthetic_rm() -> ResourceMap {
        let base_table = Table {
            name: "thing".into(),
            kind: TableKind::Base,
            path: String::new(),
            cols: vec![Column {
                name: "s".into(),
                ty: ColTy::Text,
                path: "Thing.s".into(),
            }],
            norm_cols: vec![("s".into(), "s_norm".into())],
            adjunct_cols: vec![
                Adjuncts {
                    source: "s".into(),
                    bounded: Some("s_idx".into()),
                    digest: Some("s_sha".into()),
                },
                Adjuncts {
                    source: "absent_col".into(),
                    bounded: Some("absent_idx".into()),
                    digest: None,
                },
            ],
        };
        let child_table = |name: &str| Table {
            name: name.into(),
            kind: TableKind::Elem,
            path: String::new(),
            cols: vec![],
            norm_cols: vec![],
            adjunct_cols: vec![],
        };
        let req_choice = Elem {
            json: "val".into(),
            path: String::new(),
            repeats: false,
            required: true,
            table: Some(1),
            neg_lane: false,
            binding: None,
            kind: ElemKind::Choice(vec![
                prim_elem("valString", "val_s", Prim::Str, None),
                prim_elem("valBoolean", "val_b", Prim::Bool, None),
            ]),
        };
        let rep_prim = Elem {
            json: "tags".into(),
            path: String::new(),
            repeats: true,
            required: false,
            table: Some(2),
            neg_lane: false,
            binding: None,
            kind: ElemKind::Prim(PrimCol {
                col: "v".into(),
                prim: Prim::Date,
                sort: Some("v_sort".into()),
                lexical: None,
            }),
        };
        let grp_child = Node {
            elems: vec![prim_elem("code", "code", Prim::Str, None)],
        };
        let root = Node {
            elems: vec![
                prim_elem("s", "s", Prim::Str, None),
                prim_elem("b", "b", Prim::Bool, None),
                prim_elem("i", "i", Prim::Int, None),
                prim_elem("i64", "i64", Prim::Int64, None),
                prim_elem("dec", "dec", Prim::Decimal, None),
                prim_elem("d", "d", Prim::Date, Some("d_sort")),
                prim_elem("dt", "dt", Prim::DateTime, Some("dt_sort")),
                prim_elem("tm", "tm", Prim::Time, None),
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
                req_choice,
                rep_prim,
                Elem {
                    json: "inlineGrp".into(),
                    path: String::new(),
                    repeats: false,
                    required: false,
                    table: None,
                    neg_lane: false,
                    binding: None,
                    kind: ElemKind::Group(1),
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
                    neg_lane: false,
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
                    kind: ElemKind::ResourceValue("emb_json".into()),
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
        };
        ResourceMap {
            name: "Thing".into(),
            root: 0,
            tables: vec![
                base_table,
                child_table("thing_val"),
                child_table("thing_tags"),
                child_table("thing_split"),
                child_table("thing_rep"),
            ],
            nodes: vec![root, grp_child],
            search: Default::default(),
            path_bound: 32,
            value_sets: Vec::new(),
        }
    }

    #[test]
    fn more_contained_resources_than_ordinals_are_refused() {
        let patients = vec![json!({"resourceType": "Patient"}); 32_768];
        let err = shred(
            &synthetic_rm(),
            &json!({"resourceType": "Thing", "valString": "v", "contained": patients}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("contained") && err.contains("array too long"),
            "{err}"
        );
    }

    #[test]
    fn shred_happy_path_adjuncts_and_without_required() {
        let rm = synthetic_rm();
        let doc = json!({
            "resourceType": "Thing",
            "id": "t1",
            "extension": [{"url": "http://ex/1", "valueString": "v1"}],
            "modifierExtension": [{"url": "http://ex/m", "valueBoolean": true}],
            "s": "Café",
            "_s": {"id": "s-id", "extension": [{"url": "http://ex/p", "valueInteger": 2}]},
            "b": true,
            "i": 7,
            "i64": "9000000000000",
            "dec": 1.50,
            "d": "2024-02-29",
            "dt": "2024-02-29T10:00:00Z",
            "tm": "10:00:00",
            "ref": "http://example.org/Patient/1",
            "_ref": {"id": "ref-id"},
            "valString": "chosen",
            "tags": ["2024-01-01", null],
            "_tags": [null, {"id": "t2"}],
            "inlineGrp": {"id": "ig", "code": "c1"},
            "splitGrp": {"code": "c2"},
            "repGrp": [{"code": "c3"}],
            "spillOne": {"k": "v"},
            "spillMany": [{"a": 1}, {"a": 2}],
            "embedded": {"resourceType": "Patient", "id": "p1"},
            "contained": [{"resourceType": "Patient", "id": "c1"}]
        });
        let out = shred(&rm, &doc).expect("shred ok");
        assert_eq!(out.id.as_deref(), Some("t1"));
        assert!(out.rows[0].cols.iter().any(|(c, _)| c == "s_norm"));
        assert!(out.rows[0].cols.iter().any(|(c, _)| c == "s_idx"));
        assert!(
            out.rows[0]
                .cols
                .iter()
                .any(|(c, v)| c == "s_sha" && matches!(v, SqlVal::Bytes(_)))
        );
        assert!(!out.ext.is_empty());
        assert!(!out.deep.is_empty());
        assert_eq!(out.contained.len(), 1);

        // `without_required` clears required flags including choice.
        let relaxed = without_required(&rm);
        assert!(shred(&relaxed, &json!({"resourceType": "Thing"})).is_ok());

        // Relative reference arm.
        let rel = shred(
            &relaxed,
            &json!({"resourceType": "Thing", "ref": "Patient/9"}),
        )
        .expect("relative ref");
        assert!(rel.rows[0].cols.iter().any(|(c, _)| c == "ref_type"));
    }

    #[test]
    fn shred_rejects_malformed_inputs_and_path_bound_overflow() {
        let rm = synthetic_rm();
        let relaxed = without_required(&rm);

        // Missing required choice fails on `rm`, and missing required scalar fails too.
        assert!(shred(&rm, &json!({"resourceType": "Thing"})).is_err());
        let mut req_scalar = relaxed.clone();
        req_scalar.nodes[0].elems[0].required = true;
        assert!(shred(&req_scalar, &json!({"resourceType": "Thing"})).is_err());

        for bad in [
            json!(42),
            json!({}),
            json!({"resourceType": "Patient"}),
            json!({"resourceType": "Thing", "id": 123}),
            json!({"resourceType": "Thing", "inlineGrp": {"id": 99}}),
            json!({"resourceType": "Thing", "unknown": 1}),
            json!({"resourceType": "Thing", "valString": "a", "valBoolean": true}),
            json!({"resourceType": "Thing", "b": "nope"}),
            json!({"resourceType": "Thing", "i": "nope"}),
            json!({"resourceType": "Thing", "i": 5_000_000_000_i64}),
            json!({"resourceType": "Thing", "i64": 123}),
            json!({"resourceType": "Thing", "i64": "not-an-int"}),
            json!({"resourceType": "Thing", "dec": "not-a-num"}),
            json!({"resourceType": "Thing", "d": "bad-date"}),
            json!({"resourceType": "Thing", "dt": "bad-dt"}),
            json!({"resourceType": "Thing", "s": 123}),
            json!({"resourceType": "Thing", "ref": 123}),
            json!({"resourceType": "Thing", "_inlineGrp": {"id": "x"}}),
            json!({"resourceType": "Thing", "inlineGrp": "not-obj"}),
            json!({"resourceType": "Thing", "inlineGrp": {}}),
            json!({"resourceType": "Thing", "repGrp": "not-arr"}),
            json!({"resourceType": "Thing", "repGrp": []}),
            json!({"resourceType": "Thing", "repGrp": [1]}),
            json!({"resourceType": "Thing", "repGrp": [{}]}),
            json!({"resourceType": "Thing", "_spillOne": {"id": "x"}}),
            json!({"resourceType": "Thing", "spillMany": "not-arr"}),
            json!({"resourceType": "Thing", "spillMany": []}),
            json!({"resourceType": "Thing", "_embedded": {"id": "x"}}),
            json!({"resourceType": "Thing", "embedded": "not-obj"}),
            json!({"resourceType": "Thing", "_contained": {"id": "x"}}),
            json!({"resourceType": "Thing", "contained": "not-arr"}),
            json!({"resourceType": "Thing", "contained": []}),
            json!({"resourceType": "Thing", "contained": [1]}),
            json!({"resourceType": "Thing", "tags": "not-arr"}),
            json!({"resourceType": "Thing", "_tags": "not-arr"}),
            json!({"resourceType": "Thing", "tags": []}),
            json!({"resourceType": "Thing", "tags": [null]}),
            json!({"resourceType": "Thing", "_s": "not-obj"}),
            json!({"resourceType": "Thing", "_s": {}}),
            json!({"resourceType": "Thing", "_s": {"bogus": 1}}),
            json!({"resourceType": "Thing", "_s": {"id": 1}}),
            json!({"resourceType": "Thing", "extension": "not-arr"}),
            json!({"resourceType": "Thing", "extension": []}),
            json!({"resourceType": "Thing", "extension": [1]}),
            json!({"resourceType": "Thing", "extension": [{"valueString": "no-url"}]}),
        ] {
            assert!(shred(&relaxed, &bad).is_err(), "expected error for {bad}");
        }

        // U12a path_bound refusal.
        let mut tight = relaxed.clone();
        tight.path_bound = 3;
        let err = shred(
            &tight,
            &json!({"resourceType": "Thing", "spillOne": {"k": "v"}}),
        )
        .unwrap_err();
        assert!(err.to_string().contains("U12a"), "{err}");
    }

    #[test]
    fn resource_id_must_match_the_fhir_id_production() {
        let relaxed = without_required(&synthetic_rm());
        let long = "a".repeat(65);
        for bad in ["", "a/b", "bad id", "x_y", "\u{e9}", "a\nb", long.as_str()] {
            let err = shred(&relaxed, &json!({"resourceType": "Thing", "id": bad}))
                .expect_err("an id outside R4.6 must be refused");
            assert!(err.to_string().contains("R4.6"), "{err}");
        }
        let max = "Z".repeat(64);
        for good in ["a", "A-1.b", "0", max.as_str()] {
            let out = shred(&relaxed, &json!({"resourceType": "Thing", "id": good}))
                .expect("an id inside R4.6 is accepted");
            assert_eq!(out.id.as_deref(), Some(good));
        }
    }

    /// `V9.1a`: enforced on write, by path and without echoing the value, in a
    /// single, a repeating and a choice element; skipped for a stored row.
    #[test]
    fn lexical_rules_are_enforced_on_write_only() {
        let mut rm = without_required(&synthetic_rm());
        for e in &mut rm.nodes[0].elems {
            let set = |e: &mut Elem, kind| {
                if let ElemKind::Prim(pc) = &mut e.kind {
                    pc.lexical = Some(kind);
                    pc.prim = if kind == Lexical::PositiveInt {
                        Prim::Int
                    } else {
                        Prim::Str
                    };
                    pc.sort = None;
                }
            };
            match e.json.as_str() {
                "i" => set(e, Lexical::PositiveInt),
                "tm" => set(e, Lexical::Time),
                "tags" => set(e, Lexical::Code),
                "val" => {
                    if let ElemKind::Choice(vs) = &mut e.kind {
                        set(&mut vs[0], Lexical::Uuid);
                    }
                }
                _ => {}
            }
        }
        for (path, bad, good) in [
            ("i", json!(-5), json!(5)),
            ("tm", json!("banana"), json!("10:00:00")),
            ("tags", json!(["a", "banana "]), json!(["a", "b"])),
            (
                "valString",
                json!("banana"),
                json!("urn:uuid:c757873d-ec9a-4326-a141-556f43239520"),
            ),
        ] {
            let held = json!({"resourceType": "Thing", path: bad});
            let (at, msg) = refused_at(shred(&rm, &held));
            assert_eq!(at, path);
            assert!(msg.contains("(V9.1a)"), "{msg}");
            assert!(!msg.contains("banana") && !msg.contains("-5"), "{msg}");
            shred_stored(&rm, &held).expect("a stored row is carried");
            shred(&rm, &json!({"resourceType": "Thing", path: good})).expect("a valid value");
        }
    }

    /// F-211: a `bigint` returns "7" for "007", so a spelling the column would
    /// lose is refused on write (`db:R4.2`).
    #[test]
    fn a_non_canonical_integer64_is_refused_on_write() {
        let rm = without_required(&synthetic_rm());
        let doc = |s: &str| json!({"resourceType": "Thing", "i64": s});
        for bad in ["007", "+5", "-0", "-07"] {
            let err = shred(&rm, &doc(bad)).expect_err(bad).to_string();
            assert!(err.starts_with("i64: ") && err.contains("(V9.1a)"), "{err}");
            shred_stored(&rm, &doc(bad)).expect("a stored row is carried");
        }
        for good in [
            "0",
            "7",
            "-7",
            "9223372036854775807",
            "-9223372036854775808",
        ] {
            shred(&rm, &doc(good)).expect(good);
        }
    }

    /// `U2b`: a column gets the adjuncts its map names, not a fixed pair.
    #[test]
    fn an_adjunct_is_filled_only_where_the_map_has_it() {
        for (bounded, digest) in [(true, false), (false, true)] {
            let mut rm = without_required(&synthetic_rm());
            rm.tables[0].adjunct_cols = vec![Adjuncts {
                source: "s".into(),
                bounded: bounded.then(|| "s_idx".into()),
                digest: digest.then(|| "s_sha".into()),
            }];
            let out = shred(&rm, &json!({"resourceType": "Thing", "s": "x"})).expect("shred");
            let has = |name: &str| out.rows[0].cols.iter().any(|(c, _)| c == name);
            assert_eq!((has("s_idx"), has("s_sha")), (bounded, digest));
        }
    }

    #[test]
    fn a_reference_may_carry_an_extension_and_no_value() {
        let rm = without_required(&synthetic_rm());
        let doc = json!({"resourceType": "Thing", "_ref": {"id": "why-absent"}});
        let out = shred(&rm, &doc).expect("shred");
        assert_eq!(out.ext.len(), 1);
        assert_eq!(out.ext[0].path, "ref");
        assert!(
            out.rows
                .iter()
                .flat_map(|r| &r.cols)
                .all(|(c, _)| !c.starts_with("ref_"))
        );
    }

    #[test]
    fn more_extensions_than_ordinals_are_refused() {
        let many = vec![json!({"url": "http://ex/1", "valueBoolean": true}); 32_768];
        let rm = without_required(&synthetic_rm());
        let doc = json!({"resourceType": "Thing", "extension": many});
        let (_, msg) = refused_at(shred(&rm, &doc));
        assert_eq!(msg, "extension array too long");
    }

    /// `V9.4` on a `Coding`: refused on write without echoing the code, and
    /// carried when it is already stored.
    #[test]
    fn a_coding_outside_its_set_is_refused_on_write_only() {
        let bound_to = |set| {
            let mut rm = without_required(&synthetic_rm());
            rm.value_sets = vec![BoundSet {
                url: "http://ex/vs".into(),
                codes: [("http://ex/cs".to_string(), vec!["a".to_string()])].into(),
            }];
            let elems = &mut rm.nodes[0].elems;
            let group = elems.iter_mut().find(|e| e.json == "inlineGrp");
            group.expect("inlineGrp").binding = Some(Binding {
                set,
                on: Bound::Coding,
            });
            rm
        };
        let doc = |code: &str| json!({"resourceType": "Thing", "inlineGrp": {"code": code}});

        let rm = bound_to(0);
        shred(&rm, &doc("a")).expect("a code in the set");
        let (path, msg) = refused_at(shred(&rm, &doc("zzmarkzz")));
        assert_eq!(path, "inlineGrp");
        assert!(
            msg.contains("http://ex/vs") && !msg.contains("zzmarkzz"),
            "{msg}"
        );
        shred_stored(&rm, &doc("zzmarkzz")).expect("a stored row is carried");

        // A map that names a set it does not have is no reason to panic.
        shred(&bound_to(9), &doc("zzmarkzz")).expect("no such set");
    }

    #[test]
    fn resource_type_mismatch_does_not_echo_submitted_value() {
        let mut rm = synthetic_rm();
        rm.name = "Patient".into();
        let (path, msg) = refused_at(shred(&rm, &json!({"resourceType": "zzmarkzz"})));
        assert_eq!(path, "resourceType");
        assert_eq!(msg, "expected \"Patient\"");
    }

    #[test]
    fn ords_byte_len_and_bound_handle_empty_negatives_and_multi_digit() {
        let cases: &[&[i16]] = &[
            &[],
            &[1],
            &[-1],
            &[
                1, -9, 10, -99, 100, -999, 1000, -9999, 10000, -10000, 32767, -32767, -32768,
            ],
        ];
        for ords in cases {
            let rendered = format!(
                "{{{}}}",
                ords.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            );
            assert_eq!(ords_byte_len(ords), Some(rendered.len()), "{ords:?}");
        }

        // 85 single-character negative ordinals with sign `{1,-1,...,-1}`: 2 + 84*3 + 1 = 255 bytes.
        let mut exact_255 = vec![1_i16];
        exact_255.extend(std::iter::repeat_n(-1_i16, 84));
        assert_eq!(ords_byte_len(&exact_255), Some(255));
        check_ords_bound("QuestionnaireResponse", "item.item", &exact_255, Some(255))
            .expect("255 bytes must fit");

        // Replacing the final `-1` (2 bytes) with `-10` (3 bytes) makes 256 bytes.
        let mut over_256 = vec![1_i16];
        over_256.extend(std::iter::repeat_n(-1_i16, 83));
        over_256.push(-10);
        assert_eq!(ords_byte_len(&over_256), Some(256));
        let refused = check_ords_bound("QuestionnaireResponse", "item.item", &over_256, Some(255));
        let (path, msg) = refused_at(refused);
        assert_eq!(path, "item.item");
        assert!(msg.contains("QuestionnaireResponse"), "{msg}");
        assert!(msg.contains("256 bytes"), "{msg}");
        assert!(msg.contains("255-byte column capacity"), "{msg}");
        check_ords_bound("QuestionnaireResponse", "item.item", &over_256, None)
            .expect("unbounded schemas accept 256+ bytes");
    }
}
