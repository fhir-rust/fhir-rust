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

use fhir_mariadb_map::fold::{fold, prefix_upper};
use fhir_mariadb_map::model::{RelMap, ResourceMap, SearchDef, TargetKind};
use fhir_store::search::{
    ReferenceMatch, classify_reference, date_prefix, like_escape, num_prefix, numeric_pred,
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
    let Some(t) = def.targets.iter().find(|t| t.table == 0) else {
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
        | TargetKind::Quantity { value: col, .. } => col,
        TargetKind::Reference { c_id, .. } => c_id,
    };
    Ok(format!("p.`{col}`"))
}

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
            let ors: Vec<String> = value
                .split(',')
                .map(|v| {
                    binds.push(v.to_string());
                    "p.`id` = ?".to_string()
                })
                .collect();
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        if name == "_lastUpdated" {
            let mut ors = Vec::new();
            for v in value.split(',') {
                ors.push(date_pred("p.`last_updated`", None, v, &mut binds)?);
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
        binds.push(after.to_string());
        let pred = "p.`id` > ?".to_string();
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
                let tname = &rm.tables[fhir_mariadb_map::model::index(t.table)].name;
                (
                    format!("c{d}"),
                    Some(format!(
                        "EXISTS (SELECT 1 FROM `{schema}`.`{tname}` c{d}                          WHERE c{d}.`rid` = {alias}.`id` AND "
                    )),
                )
            };
            binds.push(target_type.to_string());
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let core = format!(
                "({ref_alias}.`{c_type}` = ? AND EXISTS (SELECT 1 FROM                  `{schema}`.`{tbase}` {t_alias} WHERE {t_alias}.`id` =                  {ref_alias}.`{c_id}` AND {inner}))"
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
    let mut ors: Vec<String> = Vec::new();
    for v in value.split(',') {
        for t in &def.targets {
            let pred = target_pred(rm, def, t, v, modifier, binds)?;
            let tname = &rm.tables[fhir_mariadb_map::model::index(t.table)].name;
            if t.table == 0 {
                ors.push(pred.replace("«c»", alias));
            } else {
                let ca = format!("c{depth}x");
                ors.push(format!(
                    "EXISTS (SELECT 1 FROM `{schema}`.`{tname}` {ca} WHERE {ca}.`rid` = {alias}.`id` AND {})",
                    pred.replace("«c»", &ca)
                ));
            }
        }
    }
    Ok(format!("({})", ors.join(" OR ")))
}

fn col_is_bool(rm: &ResourceMap, table: u32, col: &str) -> bool {
    rm.tables
        .get(fhir_mariadb_map::model::index(table))
        .is_some_and(|t| {
            t.cols
                .iter()
                .any(|c| c.name == col && c.ty == fhir_mariadb_map::model::ColTy::Bool)
        })
}

/// One predicate for one target and one value. Column references use the
/// placeholder «c» for the table alias.
fn target_pred(
    rm: &ResourceMap,
    def: &SearchDef,
    t: &fhir_mariadb_map::model::SearchTarget,
    value: &str,
    modifier: Option<&str>,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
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
            TargetKind::Str { .. } | TargetKind::Reference { .. }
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
                    Some("exact") => Ok(format!("{c} = {}", b(binds, value))),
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
                Some("exact") => Ok(format!("{c} = {}", b(binds, value))),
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
            let bind_code = |binds: &mut Vec<String>, cv: &str| -> Option<String> {
                if is_bool {
                    // `ColTy::Bool` is `TINYINT(1)`: MariaDB coerces `'true'` to
                    // `0.0`, so binding the string `"true"` would match `active = 0`!
                    match cv {
                        "true" => Some(format!("{code_c} = {}", b(binds, "1"))),
                        "false" => Some(format!("{code_c} = {}", b(binds, "0"))),
                        _ => None,
                    }
                } else {
                    Some(format!("{code_c} = {}", b(binds, cv)))
                }
            };
            match value.split_once('|') {
                None => Ok(bind_code(binds, value).unwrap_or_else(|| "FALSE".to_string())),
                Some((sys, cv)) => {
                    let Some(sys_col) = system else {
                        // Bare-code element cannot match a system-qualified
                        // token unless the system part is empty.
                        return if sys.is_empty() {
                            Ok(bind_code(binds, cv).unwrap_or_else(|| "FALSE".to_string()))
                        } else {
                            Ok("FALSE".to_string())
                        };
                    };
                    let sys_c = format!("«c».`{sys_col}`");
                    if sys.is_empty() {
                        Ok(match bind_code(binds, cv) {
                            Some(cp) => format!("({sys_c} IS NULL AND {cp})"),
                            None => "FALSE".to_string(),
                        })
                    } else if cv.is_empty() {
                        Ok(format!("{sys_c} = {}", b(binds, sys)))
                    } else {
                        // Placeholders are positional: the system appears first
                        // in the SQL, so it must be bound first. A code that
                        // cannot match drops the system bind again, so no
                        // orphan value is left for the driver to reject.
                        let mark = binds.len();
                        let sys_ph = b(binds, sys);
                        Ok(match bind_code(binds, cv) {
                            Some(cp) => format!("({sys_c} = {sys_ph} AND {cp})"),
                            None => {
                                binds.truncate(mark);
                                "FALSE".to_string()
                            }
                        })
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } => {
            let lo_c = format!("«c».`{lo}`");
            let hi_c = hi.as_ref().map(|h| format!("«c».`{h}`"));
            date_pred(&lo_c, hi_c.as_deref(), value, binds)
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
            let mut parts = value.splitn(3, '|');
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
                pred = format!("({pred} AND «c».`{sc}` = {})", b(binds, sys));
            }
            if let (Some(u), Some(cc)) = (unit.filter(|s| !s.is_empty()), code) {
                pred = format!("({pred} AND «c».`{cc}` = {})", b(binds, u));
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
                ReferenceMatch::Url(url) => Ok(format!("{url_c} = {}", b(binds, url))),
                ReferenceMatch::Typed { ty, id } => Ok(format!(
                    "({ty_c} = {} AND {id_c} = {})",
                    b(binds, ty),
                    b(binds, id)
                )),
                ReferenceMatch::IdInTypes { id } => {
                    let ins: Vec<String> = types.iter().map(|t| b(binds, t)).collect();
                    Ok(format!(
                        "({ty_c} IN ({}) AND {id_c} = {})",
                        ins.join(", "),
                        b(binds, id)
                    ))
                }
                ReferenceMatch::BareId(id) => Ok(format!("{id_c} = {}", b(binds, id))),
            }
        }
        TargetKind::Uri { col } => {
            let _ = def;
            Ok(format!("«c».`{col}` = {}", b(binds, value)))
        }
    }
}

/// FHIR date comparison against a derived sort column (plus an end column
/// for Periods, where equality means overlap).
fn date_pred(
    lo_col: &str,
    hi_col: Option<&str>,
    value: &str,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    let (prefix, v) = date_prefix(value);
    let Some((lo_val, hi_val)) =
        fhir_store::search::date_bounds_utc(v, fhir_store::search::UtcFormat::Space)
    else {
        return Err(StoreError::Unsupported("invalid date value".into()));
    };
    let bind = |binds: &mut Vec<String>, v: &str| {
        binds.push(v.to_string());
        "?".to_string()
    };
    let hi_of = |binds: &mut Vec<String>| bind(binds, &hi_val);
    let end = hi_col.map(|h| h.to_string());
    Ok(match prefix {
        "eq" | "ne" => {
            let inner = match &end {
                // Period overlap: starts before the range ends, ends after
                // it begins (open-ended periods overlap everything later).
                Some(e) => {
                    let hi_b = hi_of(binds);
                    let lo_b = bind(binds, &lo_val);
                    format!(
                        "({lo_col} < {hi_b} AND coalesce({e}, '9999-12-31 23:59:59.999999') >= {lo_b})"
                    )
                }
                None => {
                    let lo_b = bind(binds, &lo_val);
                    let hi_b = hi_of(binds);
                    format!("({lo_col} >= {lo_b} AND {lo_col} < {hi_b})")
                }
            };
            if prefix == "eq" {
                inner
            } else {
                format!("NOT {inner}")
            }
        }
        "lt" => {
            let lo_b = bind(binds, &lo_val);
            format!("{lo_col} < {lo_b}")
        }
        "eb" => {
            let lo_b = bind(binds, &lo_val);
            match &end {
                Some(e) => format!("{e} < {lo_b}"),
                None => format!("{lo_col} < {lo_b}"),
            }
        }
        "gt" => {
            let hi_b = hi_of(binds);
            match &end {
                Some(e) => format!("coalesce({e}, '9999-12-31 23:59:59.999999') >= {hi_b}"),
                None => format!("{lo_col} >= {hi_b}"),
            }
        }
        "sa" => {
            let hi_b = hi_of(binds);
            format!("{lo_col} >= {hi_b}")
        }
        "ge" => {
            let lo_b = bind(binds, &lo_val);
            match &end {
                Some(e) => format!("coalesce({e}, '9999-12-31 23:59:59.999999') >= {lo_b}"),
                None => format!("{lo_col} >= {lo_b}"),
            }
        }
        "le" => {
            let hi_b = hi_of(binds);
            format!("{lo_col} < {hi_b}")
        }
        other => {
            return Err(StoreError::Unsupported(format!(
                "unsupported date prefix {other:?}"
            )));
        }
    })
}

/// Bind a numeric search value for MariaDB: expand scientific notation (e.g.
/// `1e3` -> `1000`) before `CAST(? AS DECIMAL(65,30))` so MariaDB never
/// truncates `'1e3'` to `1`, falling back to `CAST(? AS DOUBLE)` outside range.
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
