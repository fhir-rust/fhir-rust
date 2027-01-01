//! Search-query construction for MySQL (spec section 14, T64).
//!
//! Forked from the inherited PostgreSQL builder rather than shared with it: the
//! ports are independent by design (M14.0a), and parameterising one builder at
//! every point the dialects differ would be more coupling than either engine
//! gains.
//!
//! What differs, and why:
//!
//! - **Placeholders are plain `?`, not `$n`.** MySQL binds strictly in order,
//!   so every value must be emitted exactly once, in the order it is pushed —
//!   which is what `b()` already guarantees. The SQLite fork can use numbered
//!   `?n`; here the numbering would be a lie.
//! - **Identifiers are backquoted.** `"` is a string delimiter unless the server
//!   runs in `ANSI_QUOTES` mode, which a query must not assume.
//! - **`NULLS LAST` does not exist.** It is emulated with a leading
//!   `ISNULL(col)` sort term, which sorts nulls after values.
//! - **Numbers compare through `CAST(… AS DECIMAL(65,30))`.** The column holds
//!   the exact lexical form, because M3.6 requires that to survive round-trip,
//!   and text compares lexicographically — under which "9" > "10". `DECIMAL`
//!   rather than `DOUBLE` because MySQL has it and it is exact within range;
//!   the SQLite fork uses `REAL` because SQLite does not. The two ports need not
//!   agree, and here the better tool is available.
//! - **Dates need no cast.** They are `DATETIME(6)`, and the bound value is the
//!   same fixed-width UTC text the store writes, which MySQL coerces correctly.
//! - **`ILIKE` becomes `LIKE`.** Correctness does not rest on the engine's
//!   collation: every non-exact string comparison runs against the folded column
//!   whose value came from Rust's `fold::fold` (M14.5).

use fhir_mysql_map::fold::{fold, prefix_upper};
use fhir_mysql_map::model::{Elem, ElemKind, RelMap, ResourceMap, SearchDef, TargetKind};
use fhir_store::search::{
    ReferenceMatch, classify_reference, cursor_comparison, date_prefix, like_escape, num_prefix,
    numeric_pred, split_or, split_or_escaped, split_pipes, unescape,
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
        return Ok("p.`id`".to_string());
    }
    if key.code == "_lastUpdated" {
        return Ok("p.`last_updated`".to_string());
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
        // The column holds the decimal's lexical form (M3.6), under which "10"
        // sorts before "9"; order by value, as the predicates compare.
        TargetKind::Number { col } | TargetKind::Quantity { value: col, .. } => {
            return Ok(format!("CAST(p.`{col}` AS DECIMAL(65,30))"));
        }
        TargetKind::Str { col, .. }
        | TargetKind::Uri { col }
        | TargetKind::Token { code: col, .. }
        | TargetKind::Date { lo: col, .. }
        | TargetKind::TimingDate { lo: col, .. }
        | TargetKind::Range { low: col, .. } => col,
        TargetKind::Reference { c_id, .. } => c_id,
        TargetKind::BoolPresence { .. } => {
            return Err(StoreError::Unsupported(format!(
                "cannot sort by {:?}: computed boolean presence parameter",
                key.code
            )));
        }
    };
    Ok(format!("p.`{col}`"))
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
    let schema = map.schema.as_str();
    let base = &rm.base_table().name;
    let from = format!("FROM `{schema}`.`{base}` p");
    let mut sql = format!("SELECT p.`id` {from}");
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
                    "p.`id` = ?".to_string()
                })
                .collect();
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        if name == "_lastUpdated" {
            let mut ors = Vec::new();
            for v in split_or(value) {
                ors.push(date_pred("p.`last_updated`", None, None, &v, &mut binds)?);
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
        let pred = format!("p.`id` {op} ?");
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
        // MySQL has no NULLS LAST; ISNULL() sorts 0 before 1, so nulls land
        // after values under either direction.
        order.push(format!(
            "ISNULL({col}), {col} {}",
            if key.descending { "DESC" } else { "ASC" }
        ));
    }
    order.push("p.`id` ASC".to_string());
    sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    binds.push(count.to_string());
    sql.push_str(" LIMIT ?");
    binds.push(offset.to_string());
    sql.push_str(" OFFSET ?");
    // P6.3b: past this the engine fails with an error that reads as a database
    // fault. The count query's binds are a prefix of these.
    if binds.len() > MAX_BINDS {
        return Err(StoreError::Unsupported(format!(
            "search needs {} bound values; MySQL takes at most {MAX_BINDS}: \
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
            let (ref_alias, wrap) = if t.table == 0 {
                (alias.to_string(), None)
            } else {
                let tname = &rm.tables[fhir_mysql_map::model::index(t.table)].name;
                (
                    format!("c{d}"),
                    Some(format!(
                        "EXISTS (SELECT 1 FROM `{schema}`.`{tname}` c{d}                          WHERE c{d}.`rid` = {alias}.`id` AND "
                    )),
                )
            };
            let filter_sql = row_filter_sql(rm, t.table, &ref_alias, &t.filter, binds);
            let type_eq = exact_eq(&format!("{ref_alias}.`{c_type}`"), binds, target_type);
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let prefix = match filter_sql {
                Some(f) => format!("{f} AND "),
                None => String::new(),
            };
            // The join needs no cast: `id` is `utf8mb4_0900_bin`, and the binary
            // collation wins over the reference column's default one.
            let core = format!(
                "({prefix}{type_eq} AND EXISTS (SELECT 1 FROM                  `{schema}`.`{tbase}` {t_alias} WHERE {t_alias}.`id` =                  {ref_alias}.`{c_id}` AND {inner}))"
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
                let pred = target_pred(rm, def, t, v, modifier, binds)?;
                let filter_sql = row_filter_sql(rm, t.table, "«c»", &t.filter, binds);
                let combined = match filter_sql {
                    Some(f) => format!("({pred} AND {f})"),
                    None => pred,
                };
                let tname = &rm.tables[fhir_mysql_map::model::index(t.table)].name;
                if t.table == 0 {
                    into.push(combined.replace("«c»", alias));
                } else {
                    let ca = format!("c{depth}x");
                    into.push(format!(
                    "EXISTS (SELECT 1 FROM `{schema}`.`{tname}` {ca} WHERE {ca}.`rid` = {alias}.`id` AND {})",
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

/// Literal equality on a `TEXT` column.
///
/// FHIR data columns take the table's default `utf8mb4_0900_ai_ci` collation,
/// under which `Patient/A` equals `Patient/a` and `Müller` equals `muller`.
/// The plain `=` stays because it is what the index serves; the binary
/// comparison then removes what the collation over-matched. The value is bound
/// twice, since placeholders are positional.
fn exact_eq(col: &str, binds: &mut Vec<String>, value: &str) -> String {
    binds.push(value.to_string());
    binds.push(value.to_string());
    format!("({col} = ? AND CAST({col} AS BINARY) = CAST(? AS BINARY))")
}

fn row_filter_sql(
    rm: &ResourceMap,
    table: u32,
    alias: &str,
    filters: &[fhir_mysql_map::model::RowFilter],
    binds: &mut Vec<String>,
) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|f| {
            let col = format!("{alias}.`{}`", f.col);
            if col_is_bool(rm, table, &f.col) {
                match f.value.as_str() {
                    "true" => format!("{col} = 1"),
                    "false" => format!("{col} = 0"),
                    _ => "FALSE".to_string(),
                }
            } else {
                exact_eq(&col, binds, &f.value)
            }
        })
        .collect();
    Some(parts.join(" AND "))
}

fn col_is_bool(rm: &ResourceMap, table: u32, col: &str) -> bool {
    rm.tables
        .get(fhir_mysql_map::model::index(table))
        .is_some_and(|t| {
            t.cols
                .iter()
                .any(|c| c.name == col && c.ty == fhir_mysql_map::model::ColTy::Bool)
        })
}

/// One predicate for one target and one value. Column references use the
/// placeholder «c» for the table alias.
fn target_pred(
    rm: &ResourceMap,
    def: &SearchDef,
    t: &fhir_mysql_map::model::SearchTarget,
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
        "?".to_string()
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
            let c = format!("«c».`{col}`");
            // `:exact` is defined as the literal string, so it compares the
            // stored value. Everything else is case- and accent-insensitive
            // and compares the folded companion column, folding the search
            // term with the same function that produced it (P6.6). Maps
            // generated before folding existed have no companion column; fall
            // back to bare `LIKE`, which under MySQL's default collation is
            // case-insensitive and accent-insensitive but not the same fold
            // Rust applies — so "Muller" may or may not find "Müller"
            // depending on the column's collation. Regenerating the map is the
            // fix, not papering over it here.
            let Some(n) = norm else {
                return match modifier {
                    Some("exact") => Ok(exact_eq(&c, binds, value)),
                    Some("contains") => Ok(format!(
                        "{c} LIKE {} ESCAPE '\\\\'",
                        b(binds, &format!("%{}%", like_escape(value)))
                    )),
                    None | Some("text") => Ok(format!(
                        "{c} LIKE {} ESCAPE '\\\\'",
                        b(binds, &format!("{}%", like_escape(value)))
                    )),
                    Some(m) => Err(StoreError::Unsupported(format!(
                        "unsupported modifier :{m}"
                    ))),
                };
            };
            let nc = format!("«c».`{n}`");
            let folded = fold(value);
            match modifier {
                Some("exact") => Ok(exact_eq(&c, binds, value)),
                Some("contains") => Ok(format!(
                    "{nc} LIKE {} ESCAPE '\\\\'",
                    b(binds, &format!("%{}%", like_escape(&folded)))
                )),
                None | Some("text") => {
                    // A range scan rather than `LIKE $1 || '%'`: the planner
                    // only extracts a prefix from a *constant* pattern, so a
                    // bound parameter under a generic plan would degrade to a
                    // sequential scan. `>=`/`<` on a COLLATE "C" column always
                    // uses the btree index.
                    let lo = b(binds, &folded);
                    match prefix_upper(&folded) {
                        Some(hi) => Ok(format!("({nc} >= {lo} AND {nc} < {})", b(binds, &hi))),
                        // Empty term, or a term at the top of the codepoint
                        // range: only the lower bound constrains anything.
                        None => Ok(format!("{nc} >= {lo}")),
                    }
                }
                Some(m) => Err(StoreError::Unsupported(format!(
                    "unsupported modifier :{m}"
                ))),
            }
        }
        TargetKind::Token { system, code } => {
            let code_c = format!("«c».`{code}`");
            let is_bool = col_is_bool(rm, t.table, code);
            // The SQL text must not depend on the parameter's value, only on its
            // shape (the `search_sql` fuzz target enforces it), so a code that
            // cannot match is still `= ?`, bound to a value that matches nothing.
            let bind_code = |binds: &mut Vec<String>, cv: &str| -> String {
                if is_bool {
                    // `ColTy::Bool` is `TINYINT(1)`: the server coerces `'true'` to
                    // `0.0`, so binding the string would match `active = 0`. Map
                    // the two valid tokens to 1/0; anything else binds -1, which
                    // no `TINYINT(1)` holds.
                    let n = match cv {
                        "true" => "1",
                        "false" => "0",
                        _ => "-1",
                    };
                    format!("{code_c} = {}", b(binds, n))
                } else {
                    exact_eq(&code_c, binds, cv)
                }
            };
            let parts = split_pipes(raw, 2);
            match parts.get(1).map(|cv| (parts[0].as_str(), cv.as_str())) {
                None => Ok(bind_code(binds, value)),
                Some((sys, cv)) => {
                    let Some(sys_col) = system else {
                        // Bare-code element cannot match a system-qualified
                        // token unless the system part is empty.
                        return if sys.is_empty() {
                            Ok(bind_code(binds, cv))
                        } else {
                            Ok("FALSE".to_string())
                        };
                    };
                    let sys_c = format!("«c».`{sys_col}`");
                    if sys.is_empty() {
                        Ok(format!("({sys_c} IS NULL AND {})", bind_code(binds, cv)))
                    } else if cv.is_empty() {
                        Ok(exact_eq(&sys_c, binds, sys))
                    } else {
                        // Placeholders are positional: the system appears first
                        // in the SQL, so it must be bound first.
                        let sys_pred = exact_eq(&sys_c, binds, sys);
                        Ok(format!("({sys_pred} AND {})", bind_code(binds, cv)))
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi } => {
            let lo_c = format!("«c».`{lo}`");
            let end = hi.as_ref().map(|h| PeriodEnd {
                sort: format!("«c».`{h}`"),
                last: period_end_last(rm, t.table, h),
            });
            // A point value covers the span of the precision it was written in
            // (F-119), so it has a last instant, read from its lexical column.
            let point_last = match hi {
                None => lexical_col(rm, t.table, lo).map(|_| period_end_last(rm, t.table, lo)),
                Some(_) => None,
            };
            date_pred(&lo_c, end.as_ref(), point_last.as_deref(), value, binds)
        }
        TargetKind::Number { col } => {
            let (op, num) = num_prefix(value).map_err(|e| StoreError::Unsupported(e.into()))?;
            Ok(numeric_pred(
                &format!("CAST(«c».`{col}` AS DECIMAL(65,30))"),
                op,
                num,
                |v| cast_decimal_rhs(binds, v),
            ))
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
            let (op, num) = num_prefix(num).map_err(|e| StoreError::Unsupported(e.into()))?;
            let mut pred = numeric_pred(
                &format!("CAST(«c».`{vcol}` AS DECIMAL(65,30))"),
                op,
                num,
                |v| cast_decimal_rhs(binds, v),
            );
            if let (Some(sys), Some(sc)) = (sys.filter(|s| !s.is_empty()), system) {
                let eq = exact_eq(&format!("«c».`{sc}`"), binds, sys);
                pred = format!("({pred} AND {eq})");
            }
            if let (Some(u), Some(cc)) = (unit.filter(|s| !s.is_empty()), code) {
                let eq = exact_eq(&format!("«c».`{cc}`"), binds, u);
                pred = format!("({pred} AND {eq})");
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
            let ty_c = format!("«c».`{c_type}`");
            let id_c = format!("«c».`{c_id}`");
            let url_c = format!("«c».`{c_url}`");
            match classify_reference(modifier, value, types).map_err(StoreError::Unsupported)? {
                ReferenceMatch::Never => Ok("1 = 0".to_string()),
                ReferenceMatch::Url(url) => Ok(exact_eq(&url_c, binds, url)),
                ReferenceMatch::Typed { ty, id } => {
                    let ty_pred = exact_eq(&ty_c, binds, ty);
                    let id_pred = exact_eq(&id_c, binds, id);
                    Ok(format!("({ty_pred} AND {id_pred})"))
                }
                // The types come from the map, not the request, and the stored
                // type was validated against them on write.
                ReferenceMatch::IdInTypes { id } => {
                    let ins: Vec<String> = types.iter().map(|t| b(binds, t)).collect();
                    let ins = ins.join(", ");
                    let id_pred = exact_eq(&id_c, binds, id);
                    Ok(format!("({ty_c} IN ({ins}) AND {id_pred})"))
                }
                ReferenceMatch::BareId(id) => Ok(exact_eq(&id_c, binds, id)),
            }
        }
        TargetKind::Uri { col } => {
            let _ = def;
            let c = format!("«c».`{col}`");
            match modifier {
                None => Ok(exact_eq(&c, binds, value)),
                Some("below") => {
                    if value.is_empty() {
                        return Err(StoreError::Unsupported(
                            ":below requires a non-empty URI".to_string(),
                        ));
                    }
                    let bin_prefix = |binds: &mut Vec<String>, pfx: &str| {
                        let pat = b(binds, &format!("{}%", like_escape(pfx)));
                        let p_len = b(binds, pfx);
                        let p_bin = b(binds, pfx);
                        format!(
                            "({c} LIKE {pat} ESCAPE '\\\\' AND CAST(LEFT({c}, CHAR_LENGTH({p_len})) AS BINARY) = CAST({p_bin} AS BINARY))"
                        )
                    };
                    if value.ends_with('/') {
                        Ok(bin_prefix(binds, value))
                    } else {
                        let eq_p = exact_eq(&c, binds, value);
                        let pfx = format!("{value}/");
                        Ok(format!("({eq_p} OR {})", bin_prefix(binds, &pfx)))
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
            &format!("«c».`{low}`"),
            &format!("«c».`{high}`"),
            |upper, v| {
                let (value, system, code) = if upper {
                    (high, high_system, high_code)
                } else {
                    (low, low_system, low_code)
                };
                let bound = fhir_mysql_map::model::SearchTarget {
                    table: t.table,
                    kind: TargetKind::Quantity {
                        value: value.clone(),
                        system: system.clone(),
                        code: code.clone(),
                    },
                    filter: Vec::new(),
                };
                target_pred(rm, def, &bound, v, None, binds)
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
            let bc = format!("«c».`{bool_col}`");
            match token_code {
                Some("true") => {
                    let mut disj = vec![format!("{bc} = 1")];
                    for p in present_cols {
                        disj.push(format!("«c».`{p}` IS NOT NULL"));
                    }
                    Ok(format!("({})", disj.join(" OR ")))
                }
                Some("false") => {
                    let mut conj = vec![format!("({bc} IS NULL OR {bc} = 0)")];
                    for p in present_cols {
                        conj.push(format!("«c».`{p}` IS NULL"));
                    }
                    Ok(format!("({})", conj.join(" AND ")))
                }
                _ => Ok("FALSE".to_string()),
            }
        }
    }
}

/// The two SQL forms of a Period's end.
struct PeriodEnd {
    /// The stored sort column: the first instant of the stated precision.
    /// Tells whether an end is present at all.
    sort: String,
    /// The last instant the end covers, for comparing.
    last: String,
}

/// The last instant a Period end covers. The sort column holds the
/// *first* instant of the stated precision, so `2018-02` would otherwise end at
/// midnight on 1 February. The precision is read from the lexical column.
///
/// Built from `LAST_DAY` and friends rather than by adding an interval, which
/// yields NULL past the year 9999 and so would lose every value in that year.
fn period_end_last(rm: &ResourceMap, table: u32, sort_col: &str) -> String {
    let sort = format!("«c».`{sort_col}`");
    let Some(lexical) = lexical_col(rm, table, sort_col) else {
        return sort;
    };
    format!(
        "CASE CHAR_LENGTH(«c».`{lexical}`) \
         WHEN 4 THEN TIMESTAMP(CONCAT(YEAR({sort}), '-12-31'), '23:59:59.999999') \
         WHEN 7 THEN TIMESTAMP(LAST_DAY({sort}), '23:59:59.999999') \
         WHEN 10 THEN TIMESTAMP(DATE({sort}), '23:59:59.999999') \
         ELSE {sort} END"
    )
}

/// The column holding the text a temporal sort column was derived from.
fn lexical_col<'a>(rm: &'a ResourceMap, table: u32, sort_col: &str) -> Option<&'a str> {
    fn find<'a>(elems: &'a [Elem], sort_col: &str, has: &dyn Fn(&str) -> bool) -> Option<&'a str> {
        elems.iter().find_map(|e| match &e.kind {
            ElemKind::Prim(pc) if pc.sort.as_deref() == Some(sort_col) && has(&pc.col) => {
                Some(pc.col.as_str())
            }
            ElemKind::Choice(variants) => find(variants, sort_col, has),
            _ => None,
        })
    }
    let t = rm.tables.get(fhir_mysql_map::model::index(table))?;
    let has = |col: &str| t.cols.iter().any(|c| c.name == col);
    rm.nodes.iter().find_map(|n| find(&n.elems, sort_col, &has))
}

/// FHIR date comparison against a derived sort column (plus an end for
/// Periods, where equality means overlap).
///
/// A Period missing one boundary extends without limit on that side; a Period
/// missing both, like an absent value, matches no prefix.
fn date_pred(
    lo_col: &str,
    end: Option<&PeriodEnd>,
    point_last: Option<&str>,
    value: &str,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    let (prefix, v) = date_prefix(value);
    let Some((lo_val, hi_val)) =
        fhir_store::search::date_range_utc(v, fhir_store::search::UtcFormat::Space)
    else {
        return Err(StoreError::Unsupported("invalid date value".into()));
    };
    let bind = |binds: &mut Vec<String>, v: &str| {
        binds.push(v.to_string());
        "?".to_string()
    };
    // Starts before the bound; a missing start is the indefinite past.
    let starts_before = |binds: &mut Vec<String>, v: &str| {
        let ph = bind(binds, v);
        match end {
            Some(e) => format!(
                "({lo_col} < {ph} OR ({lo_col} IS NULL AND {} IS NOT NULL))",
                e.sort
            ),
            None => format!("{lo_col} < {ph}"),
        }
    };
    // Reaches the bound or later; a missing end is the indefinite future, but
    // only for a Period that is there at all.
    let reaches = |binds: &mut Vec<String>, v: &str| {
        let ph = bind(binds, v);
        match end {
            Some(e) => format!(
                "(({lo_col} IS NOT NULL OR {} IS NOT NULL) AND \
                 coalesce({}, '9999-12-31 23:59:59.999999') >= {ph})",
                e.sort, e.last
            ),
            None => match point_last {
                Some(last) => format!("({last}) >= {ph}"),
                None => format!("{lo_col} >= {ph}"),
            },
        }
    };
    let hi_val = match hi_val {
        Some(hi) => hi,
        // The range runs to the end of 9999, which no bound can follow (F-211).
        None => {
            let from_lo = || match end {
                Some(_) => reaches(binds, &lo_val),
                None => format!("{lo_col} >= {}", bind(binds, &lo_val)),
            };
            if let Some(sql) = fhir_store::search::endless_range_pred(
                prefix,
                lo_col,
                end.map(|e| e.sort.as_str()),
                from_lo,
            ) {
                return Ok(sql);
            }
            // `lt`, `ge` and `eb` compare with the start only.
            String::new()
        }
    };
    Ok(match prefix {
        "eq" | "ne" => {
            let inner = if end.is_some() {
                // Period overlap: starts before the range ends, ends after
                // it begins.
                let before = starts_before(binds, &hi_val);
                let after = reaches(binds, &lo_val);
                format!("({before} AND {after})")
            } else {
                let lo_b = bind(binds, &lo_val);
                let hi_b = bind(binds, &hi_val);
                match point_last {
                    // Contained: it starts in the range and nothing it covers
                    // reaches the end of the range.
                    Some(last) => {
                        // Placeholders are positional: the bound is bound again.
                        let hi_again = bind(binds, &hi_val);
                        format!(
                            "({lo_col} >= {lo_b} AND {lo_col} < {hi_b} AND ({last}) < {hi_again})"
                        )
                    }
                    None => format!("({lo_col} >= {lo_b} AND {lo_col} < {hi_b})"),
                }
            };
            if prefix == "eq" {
                inner
            } else if let Some(e) = end {
                // An absent Period is not "different": it matches nothing.
                format!(
                    "(({lo_col} IS NOT NULL OR {} IS NOT NULL) AND NOT {inner})",
                    e.sort
                )
            } else {
                format!("NOT {inner}")
            }
        }
        "lt" => starts_before(binds, &lo_val),
        "le" => starts_before(binds, &hi_val),
        "gt" => reaches(binds, &hi_val),
        "ge" => reaches(binds, &lo_val),
        "sa" => {
            let hi_b = bind(binds, &hi_val);
            format!("{lo_col} >= {hi_b}")
        }
        "eb" => {
            let lo_b = bind(binds, &lo_val);
            match end {
                Some(e) => format!("{} < {lo_b}", e.last),
                None => match point_last {
                    Some(last) => format!("({last}) < {lo_b}"),
                    None => format!("{lo_col} < {lo_b}"),
                },
            }
        }
        other => {
            return Err(StoreError::Unsupported(format!(
                "unsupported date prefix {other:?}"
            )));
        }
    })
}

/// Bind a numeric search value for MySQL: expand scientific notation (e.g.
/// `1e3` -> `1000`) before `CAST(? AS DECIMAL(65,30))` so MySQL never truncates
/// `'1e3'` to `1`, falling back to `CAST(? AS DOUBLE)` only outside `DECIMAL(65,30)`.
fn cast_decimal_rhs(binds: &mut Vec<String>, v: &str) -> String {
    if v.contains(['e', 'E']) {
        match fhir_store::search::expand_scientific(v) {
            Some(expanded) => {
                binds.push(expanded);
                "CAST(? AS DECIMAL(65,30))".to_string()
            }
            None => {
                binds.push(v.to_string());
                "CAST(? AS DOUBLE)".to_string()
            }
        }
    } else {
        binds.push(v.to_string());
        "CAST(? AS DECIMAL(65,30))".to_string()
    }
}

#[cfg(test)]
mod endless_range_tests {
    use super::*;

    /// F-211: a range that runs to the end of 9999 binds only its start, since
    /// no bound the column can hold follows it.
    #[test]
    fn a_range_to_the_end_of_9999_binds_only_its_start() {
        let point = |value: &str| {
            let mut binds = Vec::new();
            let sql = date_pred("c", None, Some("last"), value, &mut binds).expect("compiles");
            (sql, binds.len())
        };
        for value in ["9999", "9999-12", "9999-12-31", "9999-12-31T23:59:59Z"] {
            let (sql, bound) = point(value);
            assert!(sql.starts_with("(c >= ") && !sql.contains('<'), "{sql}");
            assert_eq!(bound, 1, "{value}");
            let (sql, bound) = point(&format!("ne{value}"));
            assert!(sql.starts_with("(c IS NOT NULL AND NOT (c >= "), "{sql}");
            assert_eq!(bound, 1, "{value}");
            assert_eq!(point(&format!("le{value}")), ("c IS NOT NULL".into(), 0));
            assert_eq!(point(&format!("gt{value}")), ("1 = 0".into(), 0));
            assert_eq!(point(&format!("sa{value}")), ("1 = 0".into(), 0));
        }
        // An open Period still reaches past it.
        let end = PeriodEnd {
            sort: "e".into(),
            last: "e".into(),
        };
        let end = Some(&end);
        let mut binds = Vec::new();
        let sql = date_pred("s", end, None, "gt9999-12-31", &mut binds).expect("compiles");
        assert_eq!(sql, "(e IS NULL AND s IS NOT NULL)");
        // The day before is an ordinary range.
        assert_eq!(point("9999-12-30").1, 3);
    }
}

#[cfg(test)]
mod escape_tests {
    use super::*;

    /// P6.2g: what is bound has its escapes resolved, and an escaped
    /// separator does not split.
    #[test]
    fn escaped_separators_are_bound_literally() {
        let map = fhir_mysql_map::model::RelMap::bundled("r5").expect("bundled map");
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
        use fhir_mysql_map::model::{RelMap, TargetKind};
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
                        let holes = q.sql.matches('?').count();
                        assert_eq!(holes, q.binds.len(), "{name}={value}: {}", q.sql);
                    }
                }
            }
        }
    }

    /// P6.3c (F-171): a negative count or offset is refused, not compiled.
    #[test]
    fn a_negative_count_or_offset_is_refused() {
        let map = fhir_mysql_map::model::RelMap::bundled("r5").expect("bundled map");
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
