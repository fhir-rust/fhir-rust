//! Search execution: compiled search targets → SQL.
//!
//! Semantics per FHIR search: AND across parameters, OR across a
//! parameter's comma-separated values and across its targets. Every user
//! value is bound as a parameter — nothing user-supplied is interpolated
//! into SQL text.

use fhir_postgresql_map::ddl::{INDEX_PREFIX_CHARS, index_prefix, is_text_col};
use fhir_postgresql_map::fold::{fold, prefix_upper};
use fhir_postgresql_map::model::{ColTy, RelMap, ResourceMap, SearchDef, Table, TargetKind};
use fhir_store::search::{
    ReferenceMatch, classify_reference, cursor_comparison, date_bounds, date_prefix,
    date_step_micros, like_escape, num_prefix, numeric_pred, split_or, split_or_escaped,
    split_pipes, unescape,
};

pub use fhir_store::search::SortKey;

use crate::StoreError;

pub struct CompiledQuery {
    pub sql: String,
    /// Same WHERE clause, counting instead of selecting (for _total).
    pub count_sql: String,
    /// How many leading binds `count_sql` uses (cursor/limit/offset binds
    /// belong only to the page query).
    pub count_binds: usize,
    pub binds: Vec<String>,
}

/// Resolve a sort key to a base-table column. Sorting on child-table
/// parameters is not supported (kept honest with an error, not a wrong
/// order).
fn sort_col(rm: &ResourceMap, key: &SortKey) -> Result<String, StoreError> {
    if key.code == "_id" {
        return Ok("p.\"id\"".to_string());
    }
    if key.code == "_lastUpdated" {
        return Ok("p.\"last_updated\"".to_string());
    }
    let Some(def) = rm.search.iter().find(|d| d.code == key.code) else {
        return Err(StoreError::Unsupported(format!(
            "unsupported sort parameter {:?}",
            key.code
        )));
    };
    // The order of one element is not the order of the parameter (`P6.2d`).
    if def.targets.len() > 1 {
        return Err(StoreError::Unsupported(format!(
            "cannot sort by {:?}: it searches more than one element",
            key.code
        )));
    }
    let Some(t) = def
        .targets
        .iter()
        .find(|t| t.table == 0 && t.filter.is_empty())
    else {
        return Err(StoreError::Unsupported(format!(
            "cannot sort by {:?}: not a base-table parameter",
            key.code
        )));
    };
    let col = match &t.kind {
        TargetKind::Str { col, .. }
        | TargetKind::Number { col }
        | TargetKind::Uri { col }
        | TargetKind::Token { code: col, .. }
        | TargetKind::Date { lo: col, .. }
        | TargetKind::TimingDate { lo: col, .. }
        | TargetKind::Range { low: col, .. }
        | TargetKind::Quantity { value: col, .. } => col,
        TargetKind::Reference { c_id, .. } => c_id,
        TargetKind::BoolPresence { .. } => {
            return Err(StoreError::Unsupported(format!(
                "cannot sort by {:?}: computed boolean presence parameter",
                key.code
            )));
        }
    };
    Ok(format!("p.\"{col}\""))
}

/// `num_prefix`, refusing also what `numeric` cannot hold (`M14.33`).
fn number(value: &str) -> Result<(&'static str, &str), StoreError> {
    let (op, num) = num_prefix(value).map_err(|e| StoreError::Unsupported(e.into()))?;
    if !crate::storable::number_fits(num) {
        return Err(StoreError::Unsupported("invalid number value".into()));
    }
    Ok((op, num))
}

/// The most values one search may bind (`P6.3b`).
const MAX_BINDS: usize = 65535;

/// Build `SELECT id FROM base WHERE …` for raw query parameters
/// (`name` or `name:modifier` → comma-separated values).
pub fn build_search_sql(
    map: &RelMap,
    rm: &ResourceMap,
    params: &[(String, String)],
    count: i64,
    offset: i64,
    sort: &[SortKey],
    after_id: Option<&str>,
) -> Result<CompiledQuery, StoreError> {
    // P6.3c: a negative page is refused here rather than handed to the
    // engine, where its meaning differs by dialect (SQLite reads LIMIT -1 as
    // no limit at all; F-171).
    if count < 0 || offset < 0 {
        return Err(StoreError::Unsupported(
            "search count and offset must not be negative".to_string(),
        ));
    }
    // M14.33: no stored text can contain it, and the engine refuses the bind.
    if params.iter().any(|(_, value)| value.contains('\0')) {
        return Err(StoreError::Unsupported(
            "a search value must not contain U+0000".to_string(),
        ));
    }
    let schema = map.schema.as_str();
    let base = &rm.base_table().name;
    let from = format!("FROM \"{schema}\".\"{base}\" p");
    let mut sql = format!("SELECT p.\"id\" {from}");
    let mut wheres: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();

    for (rawname, value) in params {
        let name = rawname.split([':', '.']).next().unwrap_or(rawname);
        if (name == "_id" || name == "_lastUpdated") && rawname != name {
            return Err(StoreError::Unsupported(format!(
                "unsupported modifier or chain on {rawname:?}"
            )));
        }
        if name == "_id" {
            let ors: Vec<String> = split_or(value)
                .into_iter()
                .map(|v| {
                    binds.push(v);
                    format!("p.\"id\" = ${}", binds.len())
                })
                .collect();
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        if name == "_lastUpdated" {
            let mut ors = Vec::new();
            for v in split_or(value) {
                ors.push(date_pred(
                    "p.\"last_updated\"",
                    None,
                    &v,
                    false,
                    None,
                    &mut binds,
                )?);
            }
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        wheres.push(param_predicate(
            map, rm, "p", rawname, value, &mut binds, 0,
        )?);
    }
    // _total counts every match; the keyset cursor narrows only the page
    // query, so it is appended after the count SQL is fixed.
    let mut where_clause = String::new();
    if !wheres.is_empty() {
        where_clause = format!(" WHERE {}", wheres.join(" AND "));
    }
    let count_sql = format!("SELECT count(*) {from}{where_clause}");
    let count_binds = binds.len();
    if let Some(after) = after_id {
        let op = cursor_comparison(sort).map_err(StoreError::Unsupported)?;
        binds.push(after.to_string());
        let pred = format!("p.\"id\" {op} ${}", binds.len());
        where_clause = if where_clause.is_empty() {
            format!(" WHERE {pred}")
        } else {
            format!("{where_clause} AND {pred}")
        };
    }
    sql.push_str(&where_clause);
    let mut order: Vec<String> = Vec::new();
    for key in sort {
        let col = sort_col(rm, key)?;
        order.push(format!(
            "{col} {} NULLS LAST",
            if key.descending { "DESC" } else { "ASC" }
        ));
    }
    order.push("p.\"id\" ASC".to_string());
    sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    binds.push(count.to_string());
    sql.push_str(&format!(" LIMIT (${}::text)::bigint", binds.len()));
    binds.push(offset.to_string());
    sql.push_str(&format!(" OFFSET (${}::text)::bigint", binds.len()));
    // P6.3b: past this the engine fails with an error that reads as a database
    // fault. The count query's binds are a prefix of these.
    if binds.len() > MAX_BINDS {
        return Err(StoreError::Unsupported(format!(
            "search needs {} bound values; PostgreSQL takes at most {MAX_BINDS}: \
             ask for fewer values at a time",
            binds.len()
        )));
    }
    Ok(CompiledQuery {
        sql,
        count_sql,
        count_binds,
        binds,
    })
}

/// The predicate for one raw (name, value) query parameter at `alias`,
/// including single-hop chained references (`subject:Patient.name=x`).
fn param_predicate(
    map: &RelMap,
    rm: &ResourceMap,
    alias: &str,
    rawname: &str,
    value: &str,
    binds: &mut Vec<String>,
    depth: usize,
) -> Result<String, StoreError> {
    let schema = map.schema.as_str();
    // Chain: "refparam[:Type].rest…" — resolve the reference, then apply
    // the rest of the chain to the referenced type.
    if let Some((head, rest)) = rawname.split_once('.') {
        if depth >= 1 {
            return Err(StoreError::Unsupported(
                "reference chains deeper than one hop are not supported".into(),
            ));
        }
        let (refname, target_type) = match head.split_once(':') {
            Some((n, t)) => (n, Some(t)),
            None => (head, None),
        };
        let Some(target_type) = target_type else {
            return Err(StoreError::Unsupported(format!(
                "chained parameter {head:?} needs an explicit type: {refname}:Type.{rest}"
            )));
        };
        let Some(def) = rm.search.iter().find(|d| d.code == refname) else {
            return Err(StoreError::Unsupported(format!(
                "unsupported search parameter {refname:?}"
            )));
        };
        let Some(target_rm) = map.resources.get(target_type) else {
            return Err(StoreError::Unsupported(format!(
                "unknown chain target type {target_type:?}"
            )));
        };
        let tbase = &target_rm.base_table().name;
        let mut ors = Vec::new();
        let mut found_ref = false;
        for t in &def.targets {
            let TargetKind::Reference {
                c_type,
                c_id,
                types,
                ..
            } = &t.kind
            else {
                continue;
            };
            found_ref = true;
            if !types.is_empty() && !types.iter().any(|allowed| allowed == target_type) {
                continue;
            }
            let d = depth;
            let ref_table = &rm.tables[fhir_postgresql_map::model::index(t.table)];
            let (ref_alias, wrap) = if t.table == 0 {
                (alias.to_string(), None)
            } else {
                let tname = &ref_table.name;
                (
                    format!("c{d}"),
                    Some(format!(
                        "EXISTS (SELECT 1 FROM \"{schema}\".\"{tname}\" c{d}                          WHERE c{d}.\"rid\" = {alias}.\"id\" AND "
                    )),
                )
            };
            let filter_sql = row_filter_sql(&ref_alias, &t.filter, ref_table, binds);
            let ty_eq = text_eq(&format!("{ref_alias}.\"{c_type}\""), target_type, binds);
            // A resource id is at most 64 characters, so its prefix is all of it.
            let ref_id = index_prefix(&format!("{ref_alias}.\"{c_id}\""));
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let prefix = match filter_sql {
                Some(f) => format!("{f} AND "),
                None => String::new(),
            };
            let core = format!(
                "({prefix}{ty_eq} AND EXISTS (SELECT 1 FROM \"{schema}\".\"{tbase}\" {t_alias} \
                 WHERE {t_alias}.\"id\" = {ref_id} AND {inner}))"
            );
            match wrap {
                Some(w) => ors.push(format!("{w}{core})")),
                None => ors.push(core),
            }
        }
        if !found_ref {
            return Err(StoreError::Unsupported(format!(
                "{refname:?} is not a reference parameter"
            )));
        }
        if ors.is_empty() {
            // P6.5 still applies when the reference excludes this target type.
            // Validate the suffix without adding binds to a constant predicate.
            let mut unused = Vec::new();
            param_predicate(map, target_rm, alias, rest, value, &mut unused, depth + 1)?;
            return Ok("FALSE".to_string());
        }
        return Ok(format!("({})", ors.join(" OR ")));
    }

    let (name, modifier) = match rawname.split_once(':') {
        Some((n, m)) => (n, Some(m)),
        None => (rawname, None),
    };
    let Some(def) = rm.search.iter().find(|d| d.code == name) else {
        return Err(StoreError::Unsupported(format!(
            "unsupported search parameter {name:?}"
        )));
    };
    if def.targets.is_empty() {
        return Err(StoreError::Unsupported(format!(
            "search parameter {name:?} is not supported: {}",
            def.note.as_deref().unwrap_or("no targets")
        )));
    }
    let timing = def
        .targets
        .iter()
        .any(|t| matches!(t.kind, TargetKind::TimingDate { .. }));
    let mut ors: Vec<String> = Vec::new();
    // P6.2g: left escaped, because a token or quantity splits it further.
    for v in split_or_escaped(value) {
        // `sa` and `eb` are about all the dates of a Timing together, which
        // one row cannot answer: none of them may be on the other side.
        let other_side = v
            .strip_prefix("sa")
            .map(|rest| format!("le{rest}"))
            .or_else(|| v.strip_prefix("eb").map(|rest| format!("ge{rest}")))
            .filter(|_| timing);
        let mut found: Vec<String> = Vec::new();
        let mut against: Vec<String> = Vec::new();
        for (negated, v, into) in [
            (false, Some(v), &mut found),
            (true, other_side.as_deref(), &mut against),
        ] {
            let Some(v) = v else { continue };
            for t in &def.targets {
                if negated && !matches!(t.kind, TargetKind::TimingDate { .. }) {
                    continue;
                }
                let table = &rm.tables[fhir_postgresql_map::model::index(t.table)];
                let pred = target_pred(def, table, t, v, modifier, binds)?;
                let filter_sql = row_filter_sql("«c»", &t.filter, table, binds);
                let combined = match filter_sql {
                    Some(f) => format!("({pred} AND {f})"),
                    None => pred,
                };
                let tname = &table.name;
                if t.table == 0 {
                    into.push(combined.replace("«c»", alias));
                } else {
                    let ca = format!("c{depth}x");
                    into.push(format!(
                    "EXISTS (SELECT 1 FROM \"{schema}\".\"{tname}\" {ca} WHERE {ca}.\"rid\" = {alias}.\"id\" AND {})",
                    combined.replace("«c»", &ca)
                ));
                }
            }
        }
        if against.is_empty() {
            ors.append(&mut found);
        } else {
            ors.push(format!(
                "(({}) AND CASE WHEN {} THEN 1 ELSE 0 END = 0)",
                found.join(" OR "),
                against.join(" OR ")
            ));
        }
    }
    Ok(format!("({})", ors.join(" OR ")))
}

fn row_filter_sql(
    alias: &str,
    filters: &[fhir_postgresql_map::model::RowFilter],
    table: &Table,
    binds: &mut Vec<String>,
) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|f| {
            let col_ref = format!("{alias}.\"{}\"", f.col);
            if is_text_col(table, &f.col) {
                text_eq(&col_ref, &f.value, binds)
            } else if table
                .cols
                .iter()
                .any(|c| c.name == f.col && matches!(c.ty, ColTy::Bool))
            {
                binds.push(f.value.clone());
                format!("{col_ref} = (${}::text)::boolean", binds.len())
            } else {
                binds.push(f.value.clone());
                format!("{col_ref} = ${}", binds.len())
            }
        })
        .collect();
    Some(parts.join(" AND "))
}

/// `col = value` on a text column, through the index over the column's prefix
/// (`M14.23a`).
fn text_eq(col: &str, value: &str, binds: &mut Vec<String>) -> String {
    binds.push(value.to_string());
    let v = format!("${}", binds.len());
    let prefix = index_prefix(col);
    // A value shorter than the prefix equals the prefix only if it equals the
    // whole column.
    if value.chars().count() < INDEX_PREFIX_CHARS {
        format!("{prefix} = {v}")
    } else {
        format!("({prefix} = {} AND {col} = {v})", index_prefix(&v))
    }
}

/// `col` starts with `term`, as a range scan of the index over the column's
/// prefix (`P6.6a`, `M14.23a`).
///
/// A range rather than `LIKE $1 || '%'`: the planner only extracts a prefix
/// from a *constant* pattern, so a bound parameter under a generic plan would
/// degrade to a sequential scan. `>=`/`<` on a COLLATE "C" expression always
/// uses the btree index.
fn starts_with(col: &str, term: &str, binds: &mut Vec<String>) -> String {
    let mut bind = |v: &str| {
        binds.push(v.to_string());
        format!("${}", binds.len())
    };
    let mut range = |expr: &str| {
        let lo = bind(term);
        match prefix_upper(term) {
            Some(hi) => format!("({expr} >= {lo} AND {expr} < {})", bind(&hi)),
            // Empty term, or a term at the top of the codepoint range: only
            // the lower bound constrains anything.
            None => format!("{expr} >= {lo}"),
        }
    };
    let prefix = index_prefix(col);
    if term.chars().count() <= INDEX_PREFIX_CHARS {
        return range(&prefix);
    }
    // The index narrows to the term's own prefix and the column decides.
    let whole = range(col);
    let head: String = term.chars().take(INDEX_PREFIX_CHARS).collect();
    format!("({prefix} = {} AND {whole})", bind(&head))
}

/// One predicate for one target and one value. Column references use the
/// placeholder «c» for the table alias.
fn target_pred(
    def: &SearchDef,
    table: &Table,
    t: &fhir_postgresql_map::model::SearchTarget,
    value: &str,
    modifier: Option<&str>,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    // P6.2g: `raw` for splitting at `|`, `value` with its escapes resolved.
    let raw = value;
    let unescaped = unescape(raw);
    let value = unescaped.as_str();
    let b = |binds: &mut Vec<String>, v: &str| {
        binds.push(v.to_string());
        format!("${}", binds.len())
    };
    // Only string and reference targets give a modifier a meaning here. On
    // every other kind the modifier used to be dropped silently, so
    // `status:not=x` ran as `status=x` and returned the opposite set
    // (clinical-safety audit 2026-11-25). Refuse it instead; `:not` can be
    // implemented later as a whole-resource complement.
    if let Some(m) = modifier
        && !matches!(
            t.kind,
            TargetKind::Str { .. } | TargetKind::Reference { .. } | TargetKind::Uri { .. }
        )
    {
        return Err(StoreError::Unsupported(format!(
            "unsupported modifier :{m}"
        )));
    }
    match &t.kind {
        TargetKind::Str { col, norm } => {
            let c = format!("«c».\"{col}\"");
            // `:exact` is defined as the literal string, so it compares the
            // stored value. Everything else is case- and accent-insensitive
            // and compares the folded companion column, folding the search
            // term with the same function that produced it (P6.6). Maps
            // generated before folding existed have no companion column; fall
            // back to ILIKE, which is case-insensitive only.
            let Some(n) = norm else {
                return match modifier {
                    Some("exact") => Ok(format!("{c} = {}", b(binds, value))),
                    Some("contains") => Ok(format!(
                        "{c} ILIKE {} ESCAPE '\\'",
                        b(binds, &format!("%{}%", like_escape(value)))
                    )),
                    None | Some("text") => Ok(format!(
                        "{c} ILIKE {} ESCAPE '\\'",
                        b(binds, &format!("{}%", like_escape(value)))
                    )),
                    Some(m) => Err(StoreError::Unsupported(format!(
                        "unsupported modifier :{m}"
                    ))),
                };
            };
            let nc = format!("«c».\"{n}\"");
            let folded = fold(value);
            match modifier {
                Some("exact") => Ok(format!("{c} = {}", b(binds, value))),
                Some("contains") => Ok(format!(
                    "{nc} LIKE {} ESCAPE '\\'",
                    b(binds, &format!("%{}%", like_escape(&folded)))
                )),
                None | Some("text") => Ok(starts_with(&nc, &folded, binds)),
                Some(m) => Err(StoreError::Unsupported(format!(
                    "unsupported modifier :{m}"
                ))),
            }
        }
        TargetKind::Token { system, code } => {
            // A boolean code is compared as text, and has no prefix index.
            let code_eq = |v: &str, binds: &mut Vec<String>| {
                let c = format!("«c».\"{code}\"");
                if is_text_col(table, code) {
                    text_eq(&c, v, binds)
                } else {
                    format!("({c})::text = {}", b(binds, v))
                }
            };
            let parts = split_pipes(raw, 2);
            match parts.get(1).map(|cv| (parts[0].as_str(), cv.as_str())) {
                None => Ok(code_eq(value, binds)),
                Some((sys, cv)) => {
                    let Some(sys_col) = system else {
                        // Bare-code element cannot match a system-qualified
                        // token unless the system part is empty.
                        return if sys.is_empty() {
                            Ok(code_eq(cv, binds))
                        } else {
                            Ok("FALSE".to_string())
                        };
                    };
                    let sys_c = format!("«c».\"{sys_col}\"");
                    if sys.is_empty() {
                        Ok(format!(
                            "({} IS NULL AND {})",
                            index_prefix(&sys_c),
                            code_eq(cv, binds)
                        ))
                    } else if cv.is_empty() {
                        Ok(text_eq(&sys_c, sys, binds))
                    } else {
                        let sys_eq = text_eq(&sys_c, sys, binds);
                        Ok(format!("({sys_eq} AND {})", code_eq(cv, binds)))
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi } => {
            let lo_c = format!("«c».\"{lo}\"");
            let hi_c = hi.as_ref().map(|h| period_end(table, h)).transpose()?;
            let is_date = table
                .cols
                .iter()
                .any(|c| c.name == *lo && c.ty == ColTy::Date);
            // A point value covers the span of the precision it was written in
            // (F-119), so it has an end, read from its lexical column.
            let point_end = match hi {
                None => point_end(table, lo, is_date).ok(),
                Some(_) => None,
            };
            date_pred(
                &lo_c,
                hi_c.as_deref(),
                value,
                is_date,
                point_end.as_deref(),
                binds,
            )
        }
        TargetKind::Number { col } => {
            let (op, num) = number(value)?;
            Ok(numeric_pred(&format!("«c».\"{col}\""), op, num, |v| {
                format!("({}::text)::numeric", b(binds, v))
            }))
        }
        TargetKind::Quantity {
            value: vcol,
            system,
            code,
        } => {
            let pieces = split_pipes(raw, 3);
            let mut parts = pieces.iter().map(String::as_str);
            let num = parts.next().unwrap_or("");
            let sys = parts.next();
            let unit = parts.next();
            let (op, num) = number(num)?;
            let mut pred = numeric_pred(&format!("«c».\"{vcol}\""), op, num, |v| {
                format!("({}::text)::numeric", b(binds, v))
            });
            if let (Some(sys), Some(sc)) = (sys.filter(|s| !s.is_empty()), system) {
                pred = format!("({pred} AND «c».\"{sc}\" = {})", b(binds, sys));
            }
            if let (Some(u), Some(cc)) = (unit.filter(|s| !s.is_empty()), code) {
                pred = format!("({pred} AND «c».\"{cc}\" = {})", b(binds, u));
            }
            // P6.2f: a part of the query with no column to test it against
            // matches nothing; dropping it would answer a wider question. A
            // Money element has no system column, but its code is an ISO 4217
            // currency, so that system is implied.
            if system.is_none() && sys.is_some_and(|s| !s.is_empty() && s != "urn:iso:std:iso:4217")
            {
                pred = format!("({pred} AND 1 = 0)");
            }
            if code.is_none() && unit.is_some_and(|u| !u.is_empty()) {
                pred = format!("({pred} AND 1 = 0)");
            }
            Ok(pred)
        }
        TargetKind::Reference {
            c_type,
            c_id,
            c_url,
            types,
        } => {
            let ty_c = format!("«c».\"{c_type}\"");
            let id_c = format!("«c».\"{c_id}\"");
            let url_c = format!("«c».\"{c_url}\"");
            match classify_reference(modifier, value, types).map_err(StoreError::Unsupported)? {
                ReferenceMatch::Never => Ok("1 = 0".to_string()),
                ReferenceMatch::Url(url) => Ok(format!("{url_c} = {}", b(binds, url))),
                ReferenceMatch::Typed { ty, id } => {
                    let ty_eq = text_eq(&ty_c, ty, binds);
                    Ok(format!("({ty_eq} AND {})", text_eq(&id_c, id, binds)))
                }
                ReferenceMatch::IdInTypes { id } => {
                    // Type names from the map, all shorter than the prefix.
                    let ins: Vec<String> = types.iter().map(|t| b(binds, t)).collect();
                    Ok(format!(
                        "({} IN ({}) AND {})",
                        index_prefix(&ty_c),
                        ins.join(", "),
                        text_eq(&id_c, id, binds)
                    ))
                }
                ReferenceMatch::BareId(id) => Ok(text_eq(&id_c, id, binds)),
            }
        }
        TargetKind::Uri { col } => {
            let _ = def;
            let c = format!("«c».\"{col}\"");
            match modifier {
                None => Ok(text_eq(&c, value, binds)),
                Some("below") => {
                    if value.is_empty() {
                        return Err(StoreError::Unsupported(
                            ":below requires a non-empty URI".to_string(),
                        ));
                    }
                    if value.ends_with('/') {
                        Ok(format!(
                            "{c} LIKE {} ESCAPE '\\'",
                            b(binds, &format!("{}%", like_escape(value)))
                        ))
                    } else {
                        let eq = text_eq(&c, value, binds);
                        let like_p = b(binds, &format!("{}/%", like_escape(value)));
                        Ok(format!("({eq} OR {c} LIKE {like_p} ESCAPE '\\')"))
                    }
                }
                Some(m) => Err(StoreError::Unsupported(format!(
                    "unsupported modifier :{m}"
                ))),
            }
        }
        TargetKind::Range {
            low,
            low_system,
            low_code,
            high,
            high_system,
            high_code,
        } => fhir_store::search::range_pred(
            raw,
            &format!("«c».\"{low}\""),
            &format!("«c».\"{high}\""),
            |upper, v| {
                let (value, system, code) = if upper {
                    (high, high_system, high_code)
                } else {
                    (low, low_system, low_code)
                };
                let bound = fhir_postgresql_map::model::SearchTarget {
                    table: t.table,
                    kind: TargetKind::Quantity {
                        value: value.clone(),
                        system: system.clone(),
                        code: code.clone(),
                    },
                    filter: Vec::new(),
                };
                target_pred(def, table, &bound, v, None, binds)
            },
        ),
        TargetKind::BoolPresence {
            bool_col,
            present_cols,
        } => {
            let parts = split_pipes(raw, 2);
            let token_code = match parts.as_slice() {
                [c] => Some(c.as_str()),
                [s, c] if s.is_empty() => Some(c.as_str()),
                _ => None,
            };
            let bc = format!("«c».\"{bool_col}\"");
            match token_code {
                Some("true") => {
                    let mut disj = vec![format!("{bc} = TRUE")];
                    for p in present_cols {
                        disj.push(format!("«c».\"{p}\" IS NOT NULL"));
                    }
                    Ok(format!("({})", disj.join(" OR ")))
                }
                Some("false") => {
                    let mut conj = vec![format!("({bc} IS NULL OR {bc} = FALSE)")];
                    for p in present_cols {
                        conj.push(format!("«c».\"{p}\" IS NULL"));
                    }
                    Ok(format!("({})", conj.join(" AND ")))
                }
                _ => Ok("FALSE".to_string()),
            }
        }
    }
}

/// The last instant a stored Period end covers.
///
/// The derived sort column holds the *first* instant of the stated value, so
/// an end of `2018-02` would otherwise stop at 1 February. The stated
/// precision is read from the lexical column, which the generator emits
/// immediately before its sort column. The calendar arithmetic is done on the
/// UTC wall clock so that the session time zone cannot move it.
fn period_end(table: &Table, sort: &str) -> Result<String, StoreError> {
    let lexical = table
        .cols
        .iter()
        .position(|c| c.name == sort)
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| table.cols.get(i))
        .filter(|c| c.ty == ColTy::Text)
        .ok_or_else(|| StoreError::Other(format!("no lexical column for {sort}")))?;
    let (end, text) = (format!("«c».\"{sort}\""), &lexical.name);
    let last = |unit: &str| {
        format!(
            "(({end} AT TIME ZONE 'UTC') + interval '1 {unit}' \
             - interval '1 microsecond') AT TIME ZONE 'UTC'"
        )
    };
    Ok(format!(
        "(CASE length(«c».\"{text}\") WHEN 4 THEN {} WHEN 7 THEN {} WHEN 10 THEN {} \
         ELSE {end} END)",
        last("year"),
        last("month"),
        last("day")
    ))
}

/// The last instant a stored point value covers: the end of its year, month or
/// day when it was written with only that precision (F-119).
///
/// Read like [`period_end`], from the lexical column before the sort column;
/// `None` when there is none. A `date` column is compared on the UTC wall
/// clock, so its end is a timestamp without a zone.
fn point_end(table: &Table, sort: &str, date_column: bool) -> Result<String, StoreError> {
    if !date_column {
        return period_end(table, sort);
    }
    let lexical = table
        .cols
        .iter()
        .position(|c| c.name == sort)
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| table.cols.get(i))
        .filter(|c| c.ty == ColTy::Text)
        .ok_or_else(|| StoreError::Other(format!("no lexical column for {sort}")))?;
    let (day, text) = (format!("«c».\"{sort}\""), &lexical.name);
    let last = |unit: &str| format!("({day} + interval '1 {unit}' - interval '1 microsecond')");
    Ok(format!(
        "(CASE length(«c».\"{text}\") WHEN 4 THEN {} WHEN 7 THEN {} ELSE {} END)",
        last("year"),
        last("month"),
        last("day")
    ))
}

/// FHIR date comparison against a derived sort column (plus an end column
/// for Periods, where equality means overlap).
///
/// A Period missing one bound is unbounded on that side. One missing both
/// (the element is absent) matches no comparison, `ne` included, exactly as
/// an absent point value matches none.
fn date_pred(
    lo_col: &str,
    hi_col: Option<&str>,
    value: &str,
    date_column: bool,
    point_end: Option<&str>,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    let (prefix, v) = date_prefix(value);
    let Some((lo, hi)) = date_bounds(v) else {
        return Err(StoreError::Unsupported("invalid date value".into()));
    };
    // Bind lazily: a parameter PostgreSQL never sees referenced is an error,
    // so each comparison binds only the bound(s) it actually uses.
    // P6.2h: nothing here may depend on the session's `TimeZone`. A value
    // written without an offset is UTC, and a `date` column is compared with
    // the bound's UTC wall clock, which is still index-usable.
    let bind = |binds: &mut Vec<String>, v: &str| {
        let has_offset =
            v.ends_with(['Z', 'z']) || v.get(11..).is_some_and(|t| t.contains(['+', '-']));
        let utc = if has_offset { "" } else { "Z" };
        binds.push(format!("{v}{utc}"));
        let instant = format!("(${}::text)::timestamptz", binds.len());
        if date_column {
            format!("({instant} AT TIME ZONE 'UTC')")
        } else {
            instant
        }
    };
    let lo_val = lo;
    // Full timestamps: the exclusive upper bound is one unit of the precision
    // written (P6.2e), added in SQL so that digits past the microsecond round
    // here as they did when the value was stored.
    // `None` only for the coarser precisions, whose end `date_bounds` gives.
    let step = date_step_micros(&lo_val).unwrap_or(1);
    let hi_of = |binds: &mut Vec<String>| match &hi {
        Some(h) => bind(binds, h),
        None => {
            let lo_b = bind(binds, &lo_val);
            format!("({lo_b} + interval '{step} microseconds')")
        }
    };
    // "Starts before `bound`": an open start does, an absent Period does not.
    let starts_before = |bound: &str| match hi_col {
        Some(e) => format!("({lo_col} < {bound} OR ({lo_col} IS NULL AND {e} IS NOT NULL))"),
        None => format!("{lo_col} < {bound}"),
    };
    // "Reaches `bound`": an open end does, an absent Period does not.
    let reaches = |bound: &str| match hi_col {
        Some(e) => format!("({e} >= {bound} OR ({e} IS NULL AND {lo_col} IS NOT NULL))"),
        None => match point_end {
            Some(pe) => format!("{pe} >= {bound}"),
            None => format!("{lo_col} >= {bound}"),
        },
    };
    Ok(match prefix {
        "eq" | "ne" => match hi_col {
            // Period overlap: starts before the range ends, ends after it
            // begins. The overlap test is never NULL, so `ne` can negate it,
            // but only for a Period that has at least one bound.
            Some(e) => {
                let hi_b = hi_of(binds);
                let lo_b = bind(binds, &lo_val);
                let overlap = format!(
                    "(({lo_col} IS NULL OR {lo_col} < {hi_b}) AND ({e} IS NULL OR {e} >= {lo_b}))"
                );
                let present = format!("({lo_col} IS NOT NULL OR {e} IS NOT NULL)");
                if prefix == "eq" {
                    format!("({present} AND {overlap})")
                } else {
                    format!("({present} AND NOT {overlap})")
                }
            }
            None => {
                let lo_b = bind(binds, &lo_val);
                let hi_b = hi_of(binds);
                // A point value is contained when it starts in the range and
                // nothing it covers reaches the end of the range.
                let inner = match point_end {
                    Some(pe) => {
                        format!("({lo_col} >= {lo_b} AND {lo_col} < {hi_b} AND {pe} < {hi_b})")
                    }
                    None => format!("({lo_col} >= {lo_b} AND {lo_col} < {hi_b})"),
                };
                if prefix == "eq" {
                    inner
                } else {
                    format!("NOT {inner}")
                }
            }
        },
        "lt" => starts_before(&bind(binds, &lo_val)),
        "eb" => {
            // Ends before: the period's end (or point value) is strictly before
            // the search range begins; open-ended periods (NULL end) never match.
            let lo_b = bind(binds, &lo_val);
            format!("{} < {lo_b}", hi_col.or(point_end).unwrap_or(lo_col))
        }
        "gt" => reaches(&hi_of(binds)),
        "sa" => {
            // Starts after: the period's start (or point value) is at or after
            // the exclusive upper bound of the search range.
            let hi_b = hi_of(binds);
            format!("{lo_col} >= {hi_b}")
        }
        "ge" => reaches(&bind(binds, &lo_val)),
        "le" => starts_before(&hi_of(binds)),
        other => {
            return Err(StoreError::Unsupported(format!(
                "unsupported date prefix {other:?}"
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `period_end` relies on the generator emitting the lexical column just
    /// before its sort column; hold every bundled Period target to that.
    #[test]
    fn every_period_end_in_the_bundled_maps_has_its_lexical_column() {
        let mut periods = 0;
        for version in RelMap::bundled_versions() {
            let map = RelMap::bundled(version).expect("bundled map");
            for rm in map.resources.values() {
                for target in rm.search.iter().flat_map(|d| &d.targets) {
                    let TargetKind::Date { hi: Some(hi), .. } = &target.kind else {
                        continue;
                    };
                    let table = &rm.tables[fhir_postgresql_map::model::index(target.table)];
                    let sql = period_end(table, hi).expect("lexical column");
                    let lexical = hi.strip_suffix("_sort").unwrap_or(hi);
                    assert!(sql.contains(&format!("length(«c».\"{lexical}")), "{sql}");
                    periods += 1;
                }
            }
        }
        assert!(periods > 0, "no Period target checked");
    }

    /// Without the text as written the precision is unknown, so the search is
    /// an error and not a wrong bound.
    #[test]
    fn a_sort_column_without_its_lexical_column_is_an_error() {
        let map = RelMap::bundled("r5").expect("bundled map");
        let mut table = map.resources["Patient"].tables[0].clone();
        let at = table.cols.iter().position(|c| c.name == "birth_date_sort");
        let at = at.expect("Patient.birthDate");
        point_end(&table, "birth_date_sort", true).expect("lexical column");
        table.cols.swap(0, at);
        for date_column in [true, false] {
            let err = point_end(&table, "birth_date_sort", date_column).expect_err("no text");
            assert!(err.to_string().contains("no lexical column"), "{err}");
        }
    }
}

#[cfg(test)]
mod escape_tests {
    use super::*;

    /// P6.2g: what is bound has its escapes resolved, and an escaped
    /// separator does not split.
    #[test]
    fn escaped_separators_are_bound_literally() {
        let map = fhir_postgresql_map::model::RelMap::bundled("r5").expect("bundled map");
        let binds = |rtype: &str, name: &str, value: &str| {
            let params = [(name.to_string(), value.to_string())];
            let query = build_search_sql(&map, &map.resources[rtype], &params, 10, 0, &[], None)
                .expect("search");
            format!("{:?}", query.binds)
        };
        for (rtype, name, value, parts) in [
            (
                "Patient",
                "identifier",
                r"http://s|a\|b",
                &["http://s", "a|b"][..],
            ),
            (
                "Patient",
                "identifier",
                r"http://s\\|b",
                &[r"http://s\", "b"],
            ),
            ("Patient", "family", r"c\$d", &["c$d"]),
            (
                "Observation",
                "value-quantity",
                r"5|http://u|m\|g",
                &["http://u", "m|g"],
            ),
        ] {
            let bound = binds(rtype, name, value);
            for part in parts {
                // As `Debug` writes it inside the list.
                let quoted = format!("{part:?}");
                let inner = &quoted[1..quoted.len() - 1];
                assert!(
                    bound.contains(inner),
                    "{name}={value}: {part:?} not in {bound}"
                );
            }
            assert!(!bound.contains(r"\\|"), "{name}={value}: {bound}");
        }
    }
}

#[cfg(test)]
mod paging_tests {
    use super::*;

    /// Without the column that holds a date's text, or a quantity's code, dates
    /// compare by their stored start, and a code matches nothing (P6.2f).
    #[test]
    fn a_search_compiles_without_the_companion_columns() {
        use fhir_postgresql_map::model::{RelMap, TargetKind};
        let full = RelMap::bundled("r5").expect("bundled map");
        let mut plain = full.clone();
        for rm in plain.resources.values_mut() {
            for target in rm.search.iter_mut().flat_map(|p| &mut p.targets) {
                if let TargetKind::Quantity { code, .. } = &mut target.kind {
                    *code = None;
                }
            }
            for node in &mut rm.nodes {
                node.elems.clear();
            }
        }
        let compile = |map: &RelMap, rtype: &str, name: &str, value: &str| {
            let params = [(name.to_string(), value.to_string())];
            build_search_sql(map, &map.resources[rtype], &params, 10, 0, &[], None)
                .unwrap_or_else(|e| panic!("{name}={value}: {e}"))
        };
        for (map, impossible) in [(&full, false), (&plain, true)] {
            let q = compile(map, "Observation", "value-quantity", "5||mg");
            assert_eq!(q.sql.contains("1 = 0"), impossible, "{}", q.sql);
            for (rtype, name) in [("Patient", "birthdate"), ("Observation", "date")] {
                for prefix in ["", "ne", "lt", "le", "gt", "ge", "sa", "eb"] {
                    for date in ["2020-02", "9999"] {
                        let value = format!("{prefix}{date}");
                        let q = compile(map, rtype, name, &value);
                        for n in 1..=q.binds.len() {
                            assert!(
                                q.sql.contains(&format!("{}{n}", "$")),
                                "{name}={value}: {}",
                                q.sql
                            );
                        }
                    }
                }
            }
        }
    }

    /// P6.3c (F-171): a negative count or offset is refused, not compiled.
    #[test]
    fn a_negative_count_or_offset_is_refused() {
        let map = fhir_postgresql_map::model::RelMap::bundled("r5").expect("bundled map");
        let rm = &map.resources["Patient"];
        for (count, offset) in [(-1, 0), (0, -1), (i64::MIN, 0)] {
            let built = build_search_sql(&map, rm, &[], count, offset, &[], None);
            assert!(
                matches!(built, Err(StoreError::Unsupported(_))),
                "{count} {offset}"
            );
        }
        build_search_sql(&map, rm, &[], 0, 0, &[], None).expect("zero is a valid page");
        build_search_sql(&map, rm, &[], 10, 20, &[], None).expect("a positive page");
    }
}
