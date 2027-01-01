//! Search-parameter compilation: resolve each SearchParameter's FHIRPath
//! expression against the built map, producing concrete (table, column)
//! targets. Parameters that use FHIRPath features beyond the supported
//! subset compile to an empty target list with a note — the server reports
//! them as unsupported rather than guessing.

use std::collections::HashMap;
use std::path::Path;

use fhir_postgresql_map::model::index;
use fhir_postgresql_map::model::{
    ColTy, Elem, ElemKind, Prim, RelMap, ResourceMap, RowFilter, SearchDef, SearchTarget, SearchTy,
    TargetKind,
};
use serde_json::Value;

use crate::GenError;
use crate::names::ucfirst;

pub fn compile_search(map: &mut RelMap, definitions_dir: &Path) -> Result<(), GenError> {
    let path = definitions_dir.join("search-parameters.json");
    let bytes =
        std::fs::read(&path).map_err(|e| GenError::Spec(format!("{}: {e}", path.display())))?;
    let bundle: Value = serde_json::from_slice(&bytes)
        .map_err(|e| GenError::Spec(format!("{}: {e}", path.display())))?;

    // resource type → [(code, ty, expression, target_types)]
    type RawParam = (String, SearchTy, Option<String>, Vec<String>);
    let mut by_base: HashMap<String, Vec<RawParam>> = HashMap::new();
    for entry in bundle
        .get("entry")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(res) = entry.get("resource") else {
            continue;
        };
        if res.get("resourceType").and_then(Value::as_str) != Some("SearchParameter") {
            continue;
        }
        let Some(code) = res.get("code").and_then(Value::as_str) else {
            continue;
        };
        let Some(ty) = res.get("type").and_then(Value::as_str).map(search_ty) else {
            continue;
        };
        let expr = res
            .get("expression")
            .and_then(Value::as_str)
            .map(str::to_string);
        let sp_targets: Vec<String> = res
            .get("target")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        for base in res
            .get("base")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            by_base.entry(base.to_string()).or_default().push((
                code.to_string(),
                ty,
                expr.clone(),
                sp_targets.clone(),
            ));
        }
    }

    for (rname, rm) in map.resources.iter_mut() {
        let Some(params) = by_base.get(rname) else {
            continue;
        };
        let mut defs = Vec::new();
        for (code, ty, expr, sp_targets) in params {
            defs.push(compile_param(
                rm,
                rname,
                code,
                *ty,
                expr.as_deref(),
                sp_targets,
            ));
        }
        defs.sort_by(|a, b| a.code.cmp(&b.code));
        rm.search = defs;
    }
    Ok(())
}

fn search_ty(s: &str) -> SearchTy {
    match s {
        "number" => SearchTy::Number,
        "date" => SearchTy::Date,
        "string" => SearchTy::String,
        "token" => SearchTy::Token,
        "reference" => SearchTy::Reference,
        "composite" => SearchTy::Composite,
        "quantity" => SearchTy::Quantity,
        "uri" => SearchTy::Uri,
        _ => SearchTy::Special,
    }
}

fn unsupported(code: &str, ty: SearchTy, note: &str) -> SearchDef {
    SearchDef {
        code: code.to_string(),
        ty,
        targets: Vec::new(),
        note: Some(note.to_string()),
    }
}

/// An arm that failed without anything being left out of the search: it is for
/// another resource type, names a variant the choice does not have, or is a
/// `SampledData`, a series of samples that no quantity compares with.
fn loses_nothing(note: &str) -> bool {
    note.starts_with("path does not start at ")
        || note.contains("no choice variant ")
        || note.ends_with("no quantity shape in \"valueSampledData\"")
}

/// A choice variant that a parameter of this type can never match, so that
/// leaving it out loses nothing: text, an age or a range of ages is not a date,
/// and so on. `variant` is the type part of the JSON name.
fn cannot_match(ty: SearchTy, variant: &str) -> bool {
    match ty {
        SearchTy::Date => matches!(variant, "String" | "Age" | "Range" | "Quantity"),
        SearchTy::Quantity => matches!(variant, "SampledData" | "String"),
        SearchTy::Reference => matches!(variant, "Attachment" | "Identifier"),
        SearchTy::Token => variant == "Range",
        SearchTy::String => variant == "Quantity",
        _ => false,
    }
}

fn compile_param(
    rm: &ResourceMap,
    rname: &str,
    code: &str,
    ty: SearchTy,
    expr: Option<&str>,
    sp_targets: &[String],
) -> SearchDef {
    if matches!(ty, SearchTy::Composite | SearchTy::Special) {
        return unsupported(code, ty, "composite/special parameters are not compiled");
    }
    let Some(expr) = expr else {
        return unsupported(code, ty, "no expression");
    };
    let mut targets = Vec::new();
    let mut notes = Vec::new();
    let arms = split_top(expr, '|');
    // R5 Appointment uses `requestedPeriod`, R4 InsurancePlan uses
    // `name | alias`. Only resolve bare elements when the whole expression
    // has that form. Losing one arm would silently omit matches (P6.1).
    let root = &rm.node(rm.root).elems;
    let relative: Option<Vec<_>> = arms
        .iter()
        .map(|arm| root.iter().find(|e| e.json == arm.trim()))
        .collect();
    if let Some(elems) = relative {
        for elem in elems {
            match targets_for(rm, 0, rm.root, elem, ty) {
                Ok(mut t) => targets.append(&mut t),
                Err(n) => return unsupported(code, ty, &format!("{}: {n}", elem.json)),
            }
        }
    } else {
        let mut lost = false;
        for alt in arms {
            match compile_alt(rm, rname, alt.trim(), ty) {
                Ok(mut t) => targets.append(&mut t),
                Err(n) => {
                    lost |= !loses_nothing(&n);
                    notes.push(n);
                }
            }
        }
        // A parameter that could miss a match is refused whole (`P6.1`).
        if lost {
            notes.retain(|n| !loses_nothing(n));
            return unsupported(code, ty, &notes.join("; "));
        }
    }
    // Fall back to `SearchParameter.target` when the FHIRPath expression had
    // no narrower `.where(resolve() is X)` restriction (e.g. R4
    // `DeviceUseStatement.patient`, R5 `patient` params, and R3 reference
    // params) so typed-reference filtering is never silently lost.
    if !sp_targets.is_empty() {
        for t in &mut targets {
            if let TargetKind::Reference { types, .. } = &mut t.kind
                && types.is_empty()
            {
                *types = sp_targets.to_vec();
            }
        }
    }
    // Deduplicate identical targets from union branches.
    let mut seen = std::collections::HashSet::new();
    targets.retain(|t| seen.insert(format!("{:?}", t)));
    SearchDef {
        code: code.to_string(),
        ty,
        targets,
        note: if notes.is_empty() {
            None
        } else {
            Some(notes.join("; "))
        },
    }
}

/// Split on `sep` at paren depth 0.
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                // Fallback: depth stays 0. Nesting depth cannot go below zero, so
                // a stray ')' at depth 0 leaves it there and the text splits as
                // if the ')' were absent.
                if let Some(shallower) = depth.checked_sub(1) {
                    depth = shallower;
                }
            }
            c if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// One path alternative → targets, or a note describing why not.
fn compile_alt(
    rm: &ResourceMap,
    rname: &str,
    alt: &str,
    ty: SearchTy,
) -> Result<Vec<SearchTarget>, String> {
    // "(Observation.value as Quantity)" → "Observation.value.ofType(Quantity)"
    let mut alt = alt.trim();
    // Choice boolean-presence idiom (`Patient.deceased.exists() and Patient.deceased != false`,
    // `Person.deceased`, `Practitioner.deceased`, P6.1).
    if ty == SearchTy::Token
        && let Some(target) = compile_bool_presence(rm, rname, alt)
    {
        return Ok(vec![target]);
    }
    let mut cast: Option<String> = None;
    if alt.starts_with('(') && alt.ends_with(')') {
        let inner = &alt[1..alt.len() - 1];
        if let Some((path, casttype)) = inner.rsplit_once(" as ") {
            alt = path.trim();
            cast = Some(casttype.trim().to_string());
        } else {
            alt = inner.trim();
        }
    }
    let mut segs: Vec<String> = split_top(alt, '.')
        .into_iter()
        .map(|s| s.trim().to_string())
        .collect();
    if let Some(c) = cast {
        segs.push(format!("ofType({c})"));
    }
    if segs.first().map(String::as_str) != Some(rname) {
        return Err(format!("path does not start at {rname}: {alt:?}"));
    }
    segs.remove(0);

    // Walk the tree.
    let mut table: u32 = 0;
    let mut node = rm.root;
    let mut leaf: Option<&Elem> = None;
    let mut ref_types: Vec<String> = Vec::new();
    let mut row_filters: Vec<(u32, RowFilter)> = Vec::new();
    let mut i = 0usize;
    while i < segs.len() {
        let seg = &segs[i];
        i += 1;
        // Supported `where(...)` forms only:
        // - `resolve() is <Type>`: recorded on `TargetKind::Reference::types`.
        // - `<col> = '<literal>'`: compiled into a row-local `RowFilter` on the
        //   current group's own table when `<col>` is a scalar primitive column
        //   there (`P6.1`, F-38).
        // Every other `where(...)` (e.g. `extension(...).exists()`, non-scalar
        // `CodeableConcept` discriminators) is refused rather than silently
        // dropped (`C0.11`, `T11.12`).
        if let Some(arg) = seg.strip_prefix("where(").and_then(|s| s.strip_suffix(')')) {
            let a = arg.trim();
            if let Some(t) = a.strip_prefix("resolve() is ")
                && !t.is_empty()
                && t.chars().all(|c| c.is_ascii_alphanumeric())
            {
                ref_types.push(t.to_string());
                continue;
            }
            if let Some((lhs, val)) = parse_value_restriction(a) {
                let (gtable, gnode) = match leaf {
                    None => (table, node),
                    Some(elem) => match &elem.kind {
                        ElemKind::Group(n) => (elem.table.unwrap_or(table), *n),
                        _ => {
                            return Err(format!(
                                "where() restriction {seg:?} cannot apply to {:?}",
                                elem.json
                            ));
                        }
                    },
                };
                let Some(felem) = rm.node(gnode).elems.iter().find(|e| e.json == lhs) else {
                    return Err(format!(
                        "where() restriction {seg:?} names unknown element {lhs:?}"
                    ));
                };
                if felem.table.is_some() {
                    return Err(format!(
                        "where() restriction {seg:?} targets a child table for {lhs:?}"
                    ));
                }
                let ElemKind::Prim(pc) = &felem.kind else {
                    return Err(format!(
                        "where() restriction {seg:?} requires a scalar primitive column, not {:?}",
                        felem.json
                    ));
                };
                if matches!(pc.prim, Prim::Decimal) {
                    return Err(format!(
                        "where() restriction {seg:?} on decimal column is not supported"
                    ));
                }
                row_filters.push((
                    gtable,
                    RowFilter {
                        col: pc.col.clone(),
                        value: val.to_string(),
                    },
                ));
                continue;
            }
            return Err(format!("unsupported where() restriction: {seg:?}"));
        }
        if seg == "first()" {
            continue;
        }
        // Skipping `exists()` would compare the element's value instead of
        // testing its presence; only `compile_bool_presence` compiles it.
        if seg == "exists()" {
            return Err("exists() is only compiled for a boolean choice".to_string());
        }
        if seg.starts_with("extension(") {
            return Err("extension() paths are not compiled".to_string());
        }
        if let Some(t) = seg
            .strip_prefix("ofType(")
            .or_else(|| seg.strip_prefix("as("))
            .and_then(|s| s.strip_suffix(')'))
        {
            // Select a choice variant from the previously matched choice.
            let Some(elem) = leaf else {
                return Err(format!("cast with no preceding element: {alt:?}"));
            };
            let ElemKind::Choice(variants) = &elem.kind else {
                // Cast on a non-choice (e.g. canonical as uri) — keep as-is.
                continue;
            };
            // A force-split choice owns a table; its variants' columns live
            // there, not in the pre-choice table.
            if let Some(t) = elem.table {
                table = t;
            }
            let want = format!("{}{}", elem.json, ucfirst(t.trim()));
            let Some(var) = variants.iter().find(|v| v.json == want) else {
                return Err(format!("no choice variant {want:?}"));
            };
            leaf = Some(var);
            continue;
        }
        if seg.contains('(') {
            return Err(format!("unsupported function segment {seg:?}"));
        }
        // Enter the previous group, if any.
        if let Some(elem) = leaf {
            match &elem.kind {
                ElemKind::Group(n) => {
                    if let Some(t) = elem.table {
                        table = t;
                    }
                    node = *n;
                }
                ElemKind::Choice(_) => {
                    return Err(format!("choice {:?} navigated without ofType()", elem.json));
                }
                _ => return Err(format!("cannot navigate into {:?}", elem.json)),
            }
        }
        let Some(elem) = rm.node(node).elems.iter().find(|e| e.json == *seg) else {
            return Err(format!("no element {seg:?} under {alt:?}"));
        };
        leaf = Some(elem);
    }
    let Some(elem) = leaf else {
        return Err(format!("empty path {alt:?}"));
    };
    let mut targets =
        targets_for(rm, table, node, elem, ty).map_err(|n| format!("{alt:?}: {n}"))?;
    if !ref_types.is_empty() {
        for t in &mut targets {
            if let TargetKind::Reference { types, .. } = &mut t.kind {
                *types = ref_types.clone();
            }
        }
    }
    if !row_filters.is_empty() {
        for t in &mut targets {
            for (ftable, rf) in &row_filters {
                if t.table != *ftable {
                    return Err(format!(
                        "where() filter on table {ftable} cannot attach to target table {}",
                        t.table
                    ));
                }
                t.filter.push(rf.clone());
            }
        }
    }
    Ok(targets)
}

/// Derive targets from the element a path landed on.
fn targets_for(
    rm: &ResourceMap,
    table: u32,
    _node: u32,
    elem: &Elem,
    ty: SearchTy,
) -> Result<Vec<SearchTarget>, String> {
    // The element's own row context.
    let (etable, enode) = match &elem.kind {
        ElemKind::Group(n) => (elem.table.unwrap_or(table), *n),
        _ => (elem.table.unwrap_or(table), u32::MAX),
    };
    let one = |t: u32, kind: TargetKind| {
        Ok(vec![SearchTarget {
            table: t,
            kind,
            filter: Vec::new(),
        }])
    };

    match (&elem.kind, ty) {
        (ElemKind::Choice(variants), _) => {
            // A choice reached without cast: compile every variant that fits.
            let mut out = Vec::new();
            for var in variants {
                match targets_for(rm, elem.table.unwrap_or(table), _node, var, ty) {
                    Ok(mut t) => out.append(&mut t),
                    Err(n) => {
                        let kind = var.json.strip_prefix(&elem.json).unwrap_or(&var.json);
                        if !cannot_match(ty, kind) {
                            return Err(format!("choice variant {:?}: {n}", var.json));
                        }
                    }
                }
            }
            if out.is_empty() {
                Err("no compilable choice variant".to_string())
            } else {
                Ok(out)
            }
        }
        (ElemKind::Prim(pc), SearchTy::Token) => one(
            etable,
            TargetKind::Token {
                system: None,
                code: pc.col.clone(),
            },
        ),
        (ElemKind::Prim(pc), SearchTy::String) => one(
            etable,
            TargetKind::Str {
                col: pc.col.clone(),
                norm: None,
            },
        ),
        (ElemKind::Prim(pc), SearchTy::Uri) => one(
            etable,
            TargetKind::Uri {
                col: pc.col.clone(),
            },
        ),
        (ElemKind::Prim(pc), SearchTy::Number) => match pc.prim {
            Prim::Int | Prim::Int64 | Prim::Decimal => one(
                etable,
                TargetKind::Number {
                    col: pc.col.clone(),
                },
            ),
            _ => Err("number parameter on non-numeric element".to_string()),
        },
        (ElemKind::Prim(pc), SearchTy::Date) => match &pc.sort {
            Some(sc) => one(
                etable,
                TargetKind::Date {
                    lo: sc.clone(),
                    hi: None,
                },
            ),
            None => Err("date parameter on element without a sort column".to_string()),
        },
        (ElemKind::Prim(pc), SearchTy::Reference) => {
            // canonical / uri references compare literally.
            one(
                etable,
                TargetKind::Uri {
                    col: pc.col.clone(),
                },
            )
        }
        (ElemKind::Group(_), _) => group_targets(rm, etable, enode, elem, ty),
        (ElemKind::RefStr(rc), SearchTy::Reference) => one(
            etable,
            TargetKind::Reference {
                c_type: rc.c_type.clone(),
                c_id: rc.c_id.clone(),
                c_url: rc.c_url.clone(),
                types: Vec::new(),
            },
        ),
        _ => Err(format!("cannot compile {:?} parameter here", ty)),
    }
}

/// The dates of a `Timing` whose elements are `elems`: its `event`s and its
/// `repeat.boundsPeriod`. A bounding duration or range names no date. Empty
/// when these elements are not a `Timing`'s.
fn timing_targets(rm: &ResourceMap, table: u32, elems: &[Elem]) -> Vec<SearchTarget> {
    let date = |t: u32, lo: &str, hi: Option<String>| SearchTarget {
        table: t,
        kind: TargetKind::TimingDate {
            lo: lo.to_string(),
            hi,
        },
        filter: Vec::new(),
    };
    let group = |e: &Elem, outer: u32| match e.kind {
        ElemKind::Group(n) => Some((e.table.unwrap_or(outer), n)),
        _ => None,
    };
    let mut out = Vec::new();
    let Some(repeat) = elems.iter().find(|e| e.json == "repeat") else {
        return out;
    };
    if let Some(event) = elems.iter().find(|e| e.json == "event")
        && let ElemKind::Prim(pc) = &event.kind
        && let Some(sort) = &pc.sort
    {
        out.push(date(event.table.unwrap_or(table), sort, None));
    }
    if let Some((rt, rn)) = group(repeat, table)
        && let Some(bounds) = rm.node(rn).elems.iter().find(|e| e.json == "bounds")
        && let ElemKind::Choice(variants) = &bounds.kind
        && let Some(period) = variants.iter().find(|v| v.json == "boundsPeriod")
        && let Some((pt, pn)) = group(period, bounds.table.unwrap_or(rt))
    {
        let sort = |name: &str| {
            let e = rm.node(pn).elems.iter().find(|e| e.json == name)?;
            match &e.kind {
                ElemKind::Prim(pc) if e.table.is_none() => pc.sort.clone(),
                _ => None,
            }
        };
        if let (Some(lo), Some(hi)) = (sort("start"), sort("end")) {
            out.push(date(pt, &lo, Some(hi)));
        }
    }
    out
}

/// The `low` and `high` of a `Range` whose elements are `elems`, when both
/// bounds are columns of one table.
fn range_target(rm: &ResourceMap, table: u32, elems: &[Elem]) -> Option<SearchTarget> {
    let bound = |name: &str| {
        let e = elems.iter().find(|e| e.json == name)?;
        let ElemKind::Group(n) = e.kind else {
            return None;
        };
        let t = e.table.unwrap_or(table);
        let col = |part: &str| {
            let p = rm.node(n).elems.iter().find(|p| p.json == part)?;
            match &p.kind {
                ElemKind::Prim(pc) if p.table.is_none() => Some(pc.col.clone()),
                _ => None,
            }
        };
        Some((t, col("value")?, col("system"), col("code")))
    };
    let (low_table, low, low_system, low_code) = bound("low")?;
    let (high_table, high, high_system, high_code) = bound("high")?;
    (low_table == high_table).then_some(SearchTarget {
        table: low_table,
        kind: TargetKind::Range {
            low,
            low_system,
            low_code,
            high,
            high_system,
            high_code,
        },
        filter: Vec::new(),
    })
}

/// Targets for a parameter landing on a complex element, by datatype shape.
fn group_targets(
    rm: &ResourceMap,
    table: u32,
    node: u32,
    elem: &Elem,
    ty: SearchTy,
) -> Result<Vec<SearchTarget>, String> {
    let elems = &rm.node(node).elems;
    let find = |name: &str| elems.iter().find(|e| e.json == name);
    let prim_col = |name: &str| -> Option<(u32, String, Option<String>)> {
        find(name).and_then(|e| match &e.kind {
            ElemKind::Prim(pc) => Some((e.table.unwrap_or(table), pc.col.clone(), pc.sort.clone())),
            _ => None,
        })
    };

    match ty {
        SearchTy::Token => {
            // CodeableConcept → its coding table; Coding/Identifier/
            // ContactPoint → in place.
            if let Some(coding) = find("coding")
                && let ElemKind::Group(cn) = coding.kind
            {
                return group_targets(
                    rm,
                    coding.table.unwrap_or(table),
                    cn,
                    coding,
                    SearchTy::Token,
                );
            }
            if let (Some((st, sys, _)), Some((ct, code, _))) =
                (prim_col("system"), prim_col("code"))
                && st == ct
            {
                return Ok(vec![SearchTarget {
                    table: ct,
                    kind: TargetKind::Token {
                        system: Some(sys),
                        code,
                    },
                    filter: Vec::new(),
                }]);
            }
            if let (Some((st, sys, _)), Some((vt, value, _))) =
                (prim_col("system"), prim_col("value"))
                && st == vt
            {
                return Ok(vec![SearchTarget {
                    table: vt,
                    kind: TargetKind::Token {
                        system: Some(sys),
                        code: value,
                    },
                    filter: Vec::new(),
                }]);
            }
            Err(format!("no token shape in {:?}", elem.json))
        }
        SearchTy::String => {
            // HumanName / Address: match any textual part.
            let mut out = Vec::new();
            for part in [
                "family",
                "text",
                "city",
                "district",
                "state",
                "postalCode",
                "country",
            ] {
                if let Some((t, col, _)) = prim_col(part) {
                    out.push(SearchTarget {
                        table: t,
                        kind: TargetKind::Str { col, norm: None },
                        filter: Vec::new(),
                    });
                }
            }
            // Repeating string parts (given, line, prefix, suffix) live in
            // their own tables.
            for part in ["given", "line", "prefix", "suffix"] {
                if let Some(e) = find(part)
                    && let (ElemKind::Prim(pc), Some(t)) = (&e.kind, e.table)
                {
                    out.push(SearchTarget {
                        table: t,
                        kind: TargetKind::Str {
                            col: pc.col.clone(),
                            norm: None,
                        },
                        filter: Vec::new(),
                    });
                }
            }
            if out.is_empty() {
                Err(format!("no string parts in {:?}", elem.json))
            } else {
                Ok(out)
            }
        }
        SearchTy::Date => {
            // Period → start/end range.
            if let (Some((t1, _, Some(lo))), Some((t2, _, Some(hi)))) =
                (prim_col("start"), prim_col("end"))
                && t1 == t2
            {
                return Ok(vec![SearchTarget {
                    table: t1,
                    kind: TargetKind::Date { lo, hi: Some(hi) },
                    filter: Vec::new(),
                }]);
            }
            // Timing → each `event`, and `repeat.boundsPeriod`.
            let timing = timing_targets(rm, table, elems);
            if !timing.is_empty() {
                return Ok(timing);
            }
            Err(format!("no date shape in {:?}", elem.json))
        }
        SearchTy::Quantity => {
            if let Some((t, value, _)) = prim_col("value") {
                let system = prim_col("system").filter(|(st, ..)| *st == t).map(|x| x.1);
                let code = prim_col("code")
                    .filter(|(ct, ..)| *ct == t)
                    .map(|x| x.1)
                    .or_else(|| {
                        prim_col("currency")
                            .filter(|(ct, ..)| *ct == t)
                            .map(|x| x.1)
                    });
                return Ok(vec![SearchTarget {
                    table: t,
                    kind: TargetKind::Quantity {
                        value,
                        system,
                        code,
                    },
                    filter: Vec::new(),
                }]);
            }
            if let Some(range) = range_target(rm, table, elems) {
                return Ok(vec![range]);
            }
            Err(format!("no quantity shape in {:?}", elem.json))
        }
        SearchTy::Reference => {
            // Reference → its parsed columns; CodeableReference → descend.
            if let Some(r) = elems.iter().find_map(|e| match &e.kind {
                ElemKind::RefStr(rc) => Some(rc.clone()),
                _ => None,
            }) {
                return Ok(vec![SearchTarget {
                    table,
                    kind: TargetKind::Reference {
                        c_type: r.c_type,
                        c_id: r.c_id,
                        c_url: r.c_url,
                        types: Vec::new(),
                    },
                    filter: Vec::new(),
                }]);
            }
            if let Some(inner) = find("reference")
                && let ElemKind::Group(n) = inner.kind
            {
                return group_targets(rm, inner.table.unwrap_or(table), n, inner, ty);
            }
            Err(format!("no reference shape in {:?}", elem.json))
        }
        SearchTy::Number => range_target(rm, table, elems)
            .map(|range| vec![range])
            .ok_or_else(|| format!("cannot compile {ty:?} on complex {:?}", elem.json)),
        _ => Err(format!("cannot compile {ty:?} on complex {:?}", elem.json)),
    }
}

/// Materialise the folded companion column for every `string` search target
/// (P6.6).
///
/// Runs after search compilation, because only then is it known which columns
/// a `string` parameter actually tests — folding every text column in the
/// schema would roughly double it for no benefit. Each `(source, folded)` pair
/// is recorded on the table so the shredder can fill it, and on the target so
/// the query planner-facing predicate can use it.
///
/// Idempotent: a map already carrying folded columns is left unchanged, so
/// regenerating does not append duplicates.
pub fn add_norm_columns(map: &mut RelMap) {
    use crate::names::Registry;
    use fhir_postgresql_map::model::{ColTy, Column};

    for rm in map.resources.values_mut() {
        // One registry per table, seeded with the names build.rs already
        // claimed, so a folded column can never collide with a data column.
        let mut regs: Vec<Registry> = rm
            .tables
            .iter()
            .map(|t| Registry::seeded(t.cols.iter().map(|c| c.name.as_str())))
            .collect();

        // Collect first: `rm.search` and `rm.tables` cannot both be borrowed
        // mutably at once.
        let mut wanted: Vec<(u32, String)> = Vec::new();
        for def in &rm.search {
            for t in &def.targets {
                if let TargetKind::Str { col, norm: None } = &t.kind {
                    wanted.push((t.table, col.clone()));
                }
            }
        }

        // A column can back several parameters (Patient.name feeds both
        // `name` and `phonetic`); fold it once.
        let mut assigned: HashMap<(u32, String), String> = HashMap::new();
        for (table, col) in wanted {
            let key = (table, col.clone());
            if assigned.contains_key(&key) {
                continue;
            }
            let t = &mut rm.tables[index(table)];
            if let Some((_, existing)) = t.norm_cols.iter().find(|(src, _)| *src == col) {
                assigned.insert(key, existing.clone());
                continue;
            }
            let path = t
                .cols
                .iter()
                .find(|c| c.name == col)
                .map(|c| c.path.clone())
                .unwrap_or_default();
            let name = regs[index(table)].claim(&format!("{col}_norm"));
            t.cols.push(Column {
                name: name.clone(),
                ty: ColTy::TextC,
                path,
            });
            t.norm_cols.push((col.clone(), name.clone()));
            assigned.insert(key, name);
        }

        for def in &mut rm.search {
            for t in &mut def.targets {
                if let TargetKind::Str { col, norm } = &mut t.kind
                    && norm.is_none()
                    && let Some(n) = assigned.get(&(t.table, col.clone()))
                {
                    *norm = Some(n.clone());
                }
            }
        }
    }
}

/// Materialise the two unbounded-string adjuncts for every `string` search
/// target (`U1`), on the ports whose engine needs them (`U9`).
///
/// Mirrors `add_norm_columns` deliberately: same pass position, same
/// per-table name registry, same idempotence. The difference is the guard —
/// `ddl::TEXT_ADJUNCTS` is false on the four engines that index and compare
/// their bound text type directly, and `U9` forbids emitting the columns
/// there. Adding two derived columns to every indexed text column in four
/// ports would be storage and write amplification paid for nothing.
///
/// Both columns are always added together. `U2` makes them a pair: a bounded
/// adjunct cannot answer equality, a digest cannot answer a prefix, and a port
/// that emitted one and called the problem solved is the failure `U2` is
/// written to prevent.
///
/// Idempotent: a map already carrying adjuncts is left unchanged.
pub fn add_adjunct_columns(map: &mut RelMap) {
    if fhir_postgresql_map::ddl::TEXT_ADJUNCTS {
        add_adjuncts_where(map, fhir_postgresql_map::ddl::needs_adjunct);
    }
}

/// [`add_adjunct_columns`] for a dialect in which `needs_adjunct` says which
/// types cannot be indexed, so that every port tests the pass, also one that
/// needs no adjuncts.
fn add_adjuncts_where(map: &mut RelMap, needs_adjunct: fn(ColTy) -> bool) {
    use crate::names::Registry;
    use fhir_postgresql_map::model::{Adjuncts, Column, TableKind};

    for rm in map.resources.values_mut() {
        let mut regs: Vec<Registry> = rm
            .tables
            .iter()
            .map(|t| Registry::seeded(t.cols.iter().map(|c| c.name.as_str())))
            .collect();

        // U2a: which adjuncts a column needs is decided by the operations the
        // search performs on it, not by its type. Collect the demand first,
        // because one column can back several parameters — `Patient.name`
        // feeds both `name` and `phonetic` — and a column reached by a `string`
        // parameter and a `token` parameter needs the union of both.
        let mut want: HashMap<(u32, String), (bool, bool)> = HashMap::new();
        for def in &rm.search {
            for t in &def.targets {
                // (bounded, digest)
                let (cols, need): (Vec<&String>, (bool, bool)) = match &t.kind {
                    // Prefix/contains *and* `:exact` — both operations, so both
                    // adjuncts. This is the case U2 was written from.
                    TargetKind::Str { col, .. } => (vec![col], (true, true)),
                    // Equality only. A bounded adjunct here would be a column
                    // no query reads (U2a).
                    TargetKind::Token { system, code } => (
                        system.iter().chain(std::iter::once(code)).collect(),
                        (false, true),
                    ),
                    // `:below` and `:above` are prefix operations over a URI,
                    // and plain match is equality — so both.
                    TargetKind::Uri { col } => (vec![col], (true, true)),
                    // A reference is searched two ways, and this rule
                    // originally covered only one of them. `subject=Patient/1`
                    // matches on the split `(c_type, c_id)`; an absolute
                    // reference matches `c_url`. Both are equality, neither has
                    // a prefix form, and `U2a` needs the adjunct on whichever
                    // column the query actually touches — so all three.
                    //
                    // Attaching to `c_url` alone was consistent with nothing:
                    // every port's `search_indexes` keys the reference index on
                    // `(c_type, c_id)`, so the index wanted a column the
                    // adjunct pass had skipped. On the four ports that
                    // materialize no adjuncts this was invisible; on Oracle it
                    // left 453 of R5's search targets unindexable (**F-50**).
                    TargetKind::Reference {
                        c_type,
                        c_id,
                        c_url,
                        ..
                    } => (vec![c_type, c_id, c_url], (false, true)),
                    // Date, Number and Quantity target derived sort columns of
                    // bounded numeric or temporal type. They are indexable and
                    // comparable already, so U1a's trigger never fires.
                    _ => (Vec::new(), (false, false)),
                };
                for c in cols {
                    let e = want.entry((t.table, c.clone())).or_insert((false, false));
                    e.0 |= need.0;
                    e.1 |= need.1;
                }
                for f in &t.filter {
                    let e = want
                        .entry((t.table, f.col.clone()))
                        .or_insert((false, false));
                    e.1 = true;
                }
            }
        }

        // U11: the extension and deep tables are search-reachable too, and they
        // reach the generator by a different road — their columns are
        // fixed-shape rather than derived from a search target, so the loop
        // above never sees them (F-46).
        //
        // Which adjuncts each needs follows U2a, by the operation performed:
        //
        //   url     a URI — `:below`/`:above` are prefixes, plain match is
        //           equality  -> both
        //   v_text  the extension's value, string semantics -> both
        //   leaf    the element name, matched exactly -> equality only
        //
        // Only columns `fixed_shape_cols` put in the map appear here, and
        // `needs_adjunct` still has the final say, so a dialect that indexes
        // its unbounded text type gets nothing.
        for (ti, t) in rm.tables.iter().enumerate() {
            if !matches!(t.kind, TableKind::Ext | TableKind::Deep) {
                continue;
            }
            for (col, need) in [
                ("url", (true, true)),
                ("v_text", (true, true)),
                ("leaf", (false, true)),
            ] {
                if t.cols.iter().any(|c| c.name == col) {
                    let e = want
                        .entry((u32::try_from(ti).expect("table index"), col.to_string()))
                        .or_insert((false, false));
                    e.0 |= need.0;
                    e.1 |= need.1;
                }
            }
        }

        let mut keys: Vec<((u32, String), (bool, bool))> = want.into_iter().collect();
        keys.sort();
        for ((table, col), (bounded, digest)) in keys {
            if !bounded && !digest {
                continue;
            }
            let t = &mut rm.tables[index(table)];
            if t.adjunct_cols.iter().any(|a| a.source == col) {
                continue;
            }
            let Some(src) = t.cols.iter().find(|c| c.name == col) else {
                continue;
            };
            // U1a, second half: a search reaching the column is not enough —
            // the dialect must also be unable to index or compare it. Without
            // this, a token search over a boolean grows two derived columns
            // that nothing can ever read.
            if !needs_adjunct(src.ty) {
                continue;
            }
            let path = src.path.clone();
            let idx = bounded.then(|| regs[index(table)].claim(&format!("{col}_idx")));
            let dig = digest.then(|| regs[index(table)].claim(&format!("{col}_h")));
            if let Some(n) = &idx {
                t.cols.push(Column {
                    name: n.clone(),
                    ty: ColTy::TextIdx,
                    path: path.clone(),
                });
            }
            if let Some(n) = &dig {
                t.cols.push(Column {
                    name: n.clone(),
                    ty: ColTy::Digest,
                    path,
                });
            }
            t.adjunct_cols.push(Adjuncts {
                source: col,
                bounded: idx,
                digest: dig,
            });
        }
    }
}

/// Compile `<R>.<elem>.exists() and <R>.<elem> != false`, or R3's bare
/// `<R>.<elem>.exists()`, when `<elem>` is a base-table choice with a boolean
/// variant and one or more sibling variants (`Patient.deceased`,
/// `Person.deceased`, `Practitioner.deceased`, `P6.1`). R3's wording is
/// "marked as deceased", so `false` there does not count, as from R4.
fn compile_bool_presence(rm: &ResourceMap, rname: &str, alt: &str) -> Option<SearchTarget> {
    let lhs_path = match alt.split_once(" and ") {
        Some((lhs, rhs)) => {
            let lhs_path = lhs.trim().strip_suffix(".exists()")?;
            let rhs_path = rhs.trim().strip_suffix("!= false")?.trim();
            if lhs_path != rhs_path {
                return None;
            }
            lhs_path
        }
        None => alt.trim().strip_suffix(".exists()")?,
    };
    let elem_name = lhs_path.strip_prefix(rname)?.strip_prefix('.')?;
    if elem_name.contains('.') || elem_name.contains('(') {
        return None;
    }
    let elem = rm
        .node(rm.root)
        .elems
        .iter()
        .find(|e| e.json == elem_name && e.table.is_none())?;
    let ElemKind::Choice(variants) = &elem.kind else {
        return None;
    };
    let mut bool_col = None;
    let mut present_cols = Vec::new();
    for var in variants {
        if var.table.is_some() {
            return None;
        }
        let ElemKind::Prim(pc) = &var.kind else {
            return None;
        };
        if matches!(pc.prim, Prim::Bool) {
            if bool_col.is_some() {
                return None;
            }
            bool_col = Some(pc.col.clone());
        } else {
            present_cols.push(pc.col.clone());
        }
    }
    let bool_col = bool_col?;
    if present_cols.is_empty() {
        return None;
    }
    Some(SearchTarget {
        table: 0,
        kind: TargetKind::BoolPresence {
            bool_col,
            present_cols,
        },
        filter: Vec::new(),
    })
}

/// Parse a simple `col = 'literal'` restriction from a `where(...)` argument.
/// Used by `compile_alt` and tested directly (`T11.10`).
fn parse_value_restriction(arg: &str) -> Option<(&str, &str)> {
    let (lhs, rhs) = arg.trim().split_once('=')?;
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    if lhs.is_empty() || !lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let val = rhs.strip_prefix('\'')?.strip_suffix('\'')?;
    if val.contains('\'') || val.contains('\\') {
        return None;
    }
    Some((lhs, val))
}

#[cfg(test)]
mod where_restriction_tests {
    use super::{compile_alt, parse_value_restriction};
    use fhir_postgresql_map::model::{
        Elem, ElemKind, Node, Prim, PrimCol, ResourceMap, RowFilter, SearchTy, TargetKind,
    };

    fn prim_elem(json: &str, col: &str) -> Elem {
        Elem {
            json: json.into(),
            path: json.into(),
            repeats: false,
            table: None,
            required: false,
            binding: None,
            neg_lane: false,
            kind: ElemKind::Prim(PrimCol {
                col: col.into(),
                sort: None,
                prim: Prim::Str,
                lexical: None,
            }),
        }
    }

    #[test]
    fn value_restriction_compiles_for_scalar_column_and_refuses_others() {
        assert_eq!(
            parse_value_restriction("type='composed-of'"),
            Some(("type", "composed-of"))
        );
        assert_eq!(
            parse_value_restriction("  code = 'final' "),
            Some(("code", "final"))
        );
        assert_eq!(parse_value_restriction("resolve() is Patient"), None);
        assert_eq!(
            parse_value_restriction("extension('http://example.org').exists()"),
            None
        );

        let rm = ResourceMap {
            name: "ActivityDefinition".into(),
            root: 0,
            nodes: vec![
                Node {
                    elems: vec![
                        Elem {
                            json: "relatedArtifact".into(),
                            path: "ActivityDefinition.relatedArtifact".into(),
                            repeats: true,
                            table: Some(1),
                            required: false,
                            binding: None,
                            neg_lane: false,
                            kind: ElemKind::Group(1),
                        },
                        Elem {
                            json: "identifier".into(),
                            path: "ActivityDefinition.identifier".into(),
                            repeats: true,
                            table: Some(2),
                            required: false,
                            binding: None,
                            neg_lane: false,
                            kind: ElemKind::Group(2),
                        },
                    ],
                },
                Node {
                    elems: vec![prim_elem("type", "type"), prim_elem("resource", "resource")],
                },
                Node {
                    elems: vec![
                        Elem {
                            json: "type".into(),
                            path: "Identifier.type".into(),
                            repeats: false,
                            table: None,
                            required: false,
                            binding: None,
                            neg_lane: false,
                            kind: ElemKind::Group(3),
                        },
                        prim_elem("value", "value"),
                    ],
                },
                Node { elems: Vec::new() },
            ],
            tables: Vec::new(),
            search: Vec::new(),
            path_bound: 0,
            value_sets: Vec::new(),
        };

        let compiled = compile_alt(
            &rm,
            "ActivityDefinition",
            "ActivityDefinition.relatedArtifact.where(type='derived-from').resource",
            SearchTy::Reference,
        )
        .expect("scalar where() restriction must compile");
        assert_eq!(compiled.len(), 1);
        assert_eq!(compiled[0].table, 1);
        assert_eq!(
            compiled[0].filter,
            vec![RowFilter {
                col: "type".into(),
                value: "derived-from".into()
            }]
        );
        assert!(matches!(
            &compiled[0].kind,
            TargetKind::Uri { col } if col == "resource"
        ));

        // Non-scalar discriminator (`Identifier.type` is a CodeableConcept Group)
        // must still be refused rather than silently dropped.
        let err = compile_alt(
            &rm,
            "ActivityDefinition",
            "ActivityDefinition.identifier.where(type='SNO')",
            SearchTy::Token,
        )
        .expect_err("non-scalar where() must be refused");
        assert!(err.contains("scalar primitive column"), "{err}");

        // Arbitrary `where(extension(...).exists())` must be refused, never
        // dropped as if it were a typed-reference restriction.
        let ext_err = compile_alt(
            &rm,
            "ActivityDefinition",
            "ActivityDefinition.relatedArtifact.where(extension('http://example.org/x').exists()).resource",
            SearchTy::Reference,
        )
        .expect_err("extension() inside where() must be refused");
        assert!(
            ext_err.contains("unsupported where() restriction"),
            "{ext_err}"
        );
    }
}

#[cfg(test)]
mod adjunct_rules {
    use std::collections::BTreeMap;

    use super::add_adjuncts_where;
    use fhir_postgresql_map::ddl::{TEXT_ADJUNCTS, needs_adjunct};
    use fhir_postgresql_map::model::{
        ColTy, Column, Node, RelMap, ResourceMap, RowFilter, SearchDef, SearchTarget, SearchTy,
        Table, TableKind, TargetKind,
    };

    /// `U2a`: a column gets the adjuncts of the operations a search performs on
    /// it, the union when several parameters reach it, and none when the
    /// dialect can index its type or no search reaches it.
    #[test]
    fn each_column_gets_the_adjuncts_its_searches_use() {
        let table = |name: &str, kind, cols: &[(&str, ColTy)]| Table {
            name: name.into(),
            kind,
            path: "T".into(),
            cols: cols
                .iter()
                .map(|(name, ty)| Column {
                    name: (*name).into(),
                    ty: *ty,
                    path: format!("T.{name}"),
                })
                .collect(),
            norm_cols: Vec::new(),
            adjunct_cols: Vec::new(),
        };
        let text = |name| (name, ColTy::Text);
        let base = [
            text("name"),
            text("name_h"),
            text("sys"),
            text("code"),
            text("both"),
            text("link"),
            text("r_type"),
            text("r_id"),
            text("r_url"),
            text("disc"),
            text("unsearched"),
            ("flag", ColTy::Bool),
            ("day", ColTy::Date),
        ];
        let str_of = |col: &str| TargetKind::Str {
            col: col.into(),
            norm: None,
        };
        let token = |system: Option<&str>, code: &str| TargetKind::Token {
            system: system.map(Into::into),
            code: code.into(),
        };
        let targets = [
            str_of("name"),
            token(Some("sys"), "code"),
            str_of("both"),
            token(None, "both"),
            token(None, "flag"),
            token(None, "gone"),
            TargetKind::Uri { col: "link".into() },
            TargetKind::Reference {
                c_type: "r_type".into(),
                c_id: "r_id".into(),
                c_url: "r_url".into(),
                types: Vec::new(),
            },
            TargetKind::Date {
                lo: "day".into(),
                hi: None,
            },
        ];
        let rm = ResourceMap {
            name: "T".into(),
            root: 0,
            nodes: vec![Node { elems: Vec::new() }],
            tables: vec![
                table("t", TableKind::Base, &base),
                table(
                    "t_ext",
                    TableKind::Ext,
                    &["url", "v_text", "leaf", "path"].map(text),
                ),
            ],
            search: vec![SearchDef {
                code: "all".into(),
                ty: SearchTy::Token,
                targets: targets
                    .into_iter()
                    .map(|kind| SearchTarget {
                        table: 0,
                        kind,
                        filter: Vec::new(),
                    })
                    .chain(std::iter::once(SearchTarget {
                        table: 0,
                        kind: TargetKind::Uri { col: "link".into() },
                        filter: vec![RowFilter {
                            col: "disc".into(),
                            value: "composed-of".into(),
                        }],
                    }))
                    .collect(),
                note: None,
            }],
            path_bound: 0,
            value_sets: Vec::new(),
        };
        let mut map = RelMap {
            fhir_version: "5.0.0".into(),
            schema: "r5".into(),
            resources: BTreeMap::from([("T".to_string(), rm)]),
        };
        add_adjuncts_where(&mut map, |ty| ty == ColTy::Text);

        let found = |map: &RelMap, table: usize| -> Vec<(String, bool, bool)> {
            let t = &map.resources["T"].tables[table];
            for a in &t.adjunct_cols {
                for (name, ty) in [(&a.bounded, ColTy::TextIdx), (&a.digest, ColTy::Digest)] {
                    if let Some(name) = name {
                        let cols: Vec<_> = t.cols.iter().filter(|c| c.name == *name).collect();
                        assert_eq!(cols.len(), 1, "{name}");
                        assert_eq!(
                            (cols[0].ty, &cols[0].path),
                            (ty, &format!("T.{}", a.source))
                        );
                    }
                }
            }
            t.adjunct_cols
                .iter()
                .map(|a| (a.source.clone(), a.bounded.is_some(), a.digest.is_some()))
                .collect()
        };
        let want = |rows: &[(&str, bool, bool)]| -> Vec<(String, bool, bool)> {
            rows.iter()
                .map(|(s, b, d)| ((*s).to_string(), *b, *d))
                .collect()
        };
        let on_base = want(&[
            ("both", true, true),
            ("code", false, true),
            ("disc", false, true),
            ("link", true, true),
            ("name", true, true),
            ("r_id", false, true),
            ("r_type", false, true),
            ("r_url", false, true),
            ("sys", false, true),
        ]);
        assert_eq!(found(&map, 0), on_base);
        let on_ext = want(&[
            ("leaf", false, true),
            ("url", true, true),
            ("v_text", true, true),
        ]);
        assert_eq!(found(&map, 1), on_ext);

        // Idempotent, as regenerating from a finished map must be.
        let columns = map.resources["T"].tables[0].cols.len();
        add_adjuncts_where(&mut map, |ty| ty == ColTy::Text);
        assert_eq!(found(&map, 0), on_base);
        assert_eq!(map.resources["T"].tables[0].cols.len(), columns);
    }

    /// `U1a`, second half: the dialect decides. A type it can index and compare
    /// must never grow an adjunct, however a search reaches it.
    ///
    /// Mutation-verified (`T11.10`): making `needs_adjunct` return `true`
    /// unconditionally fails this, and that mutation is exactly the bug this
    /// test was written after — a token search over a boolean was growing a
    /// derived column nothing could read.
    #[test]
    fn indexable_types_never_need_an_adjunct() {
        for ty in [
            ColTy::Bool,
            ColTy::Int,
            ColTy::BigInt,
            ColTy::Date,
            ColTy::Timestamptz,
            ColTy::TextC,
            ColTy::TextIdx,
            ColTy::Digest,
        ] {
            assert!(
                !needs_adjunct(ty),
                "{ty:?} indexes and compares as bound; an adjunct over it is a \
                 column nothing reads"
            );
        }
    }

    /// A dialect that materializes adjuncts must say *some* type needs them,
    /// and one that does not must say none do. The two constants cannot
    /// disagree without one of them being wrong.
    #[test]
    fn the_two_dialect_answers_agree() {
        let any = [ColTy::Text, ColTy::Numeric, ColTy::Jsonb]
            .into_iter()
            .any(needs_adjunct);
        assert_eq!(
            any, TEXT_ADJUNCTS,
            "TEXT_ADJUNCTS says {TEXT_ADJUNCTS} but needs_adjunct says {any}"
        );
    }
}

#[cfg(test)]
mod split_top_tests {
    use super::*;

    #[test]
    fn split_top_ignores_separators_inside_parens() {
        assert_eq!(split_top("a(b|c)|d", '|'), vec!["a(b|c)", "d"]);
    }

    #[test]
    fn split_top_floors_depth_at_zero_for_a_stray_close_paren() {
        // Fallback: 0. The stray ')' leaves depth at 0, so the '|' after it
        // still splits; a wrapped or saturated-high depth would swallow it.
        assert_eq!(split_top("a)|b", '|'), vec!["a)", "b"]);
    }

    #[test]
    fn compile_search_skips_incomplete_entries_and_rejects_bad_json() {
        let dir = std::env::temp_dir().join(format!(
            "fhir-postgresql-search-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut map = RelMap {
            fhir_version: "r5".into(),
            schema: "r5".into(),
            resources: std::collections::BTreeMap::new(),
        };

        // Invalid JSON fails loudly.
        std::fs::write(dir.join("search-parameters.json"), "{bad").unwrap();
        assert!(compile_search(&mut map, &dir).is_err());

        // Malformed / non-SearchParameter entries are skipped cleanly.
        let bundle = serde_json::json!({
            "resourceType": "Bundle",
            "entry": [
                {},
                {"resource": {"resourceType": "Patient"}},
                {"resource": {"resourceType": "SearchParameter"}},
                {"resource": {"resourceType": "SearchParameter", "code": "x"}}
            ]
        });
        std::fs::write(
            dir.join("search-parameters.json"),
            serde_json::to_vec(&bundle).unwrap(),
        )
        .unwrap();
        compile_search(&mut map, &dir).expect("valid bundle skips incomplete entries");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patient() -> ResourceMap {
        let mut map = fhir_postgresql_map::model::RelMap::bundled("r5").expect("bundled r5 map");
        map.resources.remove("Patient").expect("Patient")
    }

    /// R3 writes `Patient.deceased.exists()`. Both the boolean and the date
    /// variant count, so it must not compile to the boolean column alone.
    #[test]
    fn a_bare_exists_on_a_boolean_choice_tests_presence() {
        let rm = patient();
        let expression = "Patient.deceased.exists()";
        let targets = compile_alt(&rm, "Patient", expression, SearchTy::Token).expect("compiles");
        assert!(
            matches!(
                targets.as_slice(),
                [SearchTarget { kind: TargetKind::BoolPresence { present_cols, .. }, .. }]
                    if !present_cols.is_empty()
            ),
            "{targets:?}"
        );
    }

    /// Any other `exists()` is refused: ignoring it would compare the value.
    #[test]
    fn any_other_exists_is_not_compiled() {
        let rm = patient();
        for ty in [SearchTy::Token, SearchTy::Date] {
            let got = compile_alt(&rm, "Patient", "Patient.birthDate.exists()", ty);
            assert!(got.is_err(), "{got:?}");
        }
    }
}
