//! Search-query construction for SQLite (spec section 14, T64).
//!
//! Forked from the inherited PostgreSQL `search` module rather than shared with
//! it: the two ports are independent by design, and a shared builder would have
//! to be parameterised at every one of the ~18 points where the dialects differ,
//! which is more coupling than either engine benefits from.
//!
//! What actually differs, and why:
//!
//! - **Placeholders** are `?n`, not `$n`. SQLite numbers parameters too, so the
//!   builder's bind bookkeeping carries over unchanged.
//! - **No casts.** Everything is stored with TEXT affinity (M14.10), so
//!   `($n::text)::numeric` and friends have nothing to convert.
//! - **Numbers compare as REAL, explicitly.** A numeric column holds its exact
//!   lexical form (M3.6 requires that to survive round-trip), and text compares
//!   lexicographically, under which "9" > "10". `CAST(… AS REAL)` restores
//!   arithmetic ordering. It costs the index — the range scan becomes a table
//!   scan — which is the price of correctness until the derived sort columns of
//!   M14.11 exist. Correct and slow beats fast and wrong.
//! - **Dates need no cast.** They are stored as fixed-width ISO-8601 in UTC
//!   (M14.12), so lexicographic order already is chronological order — which is
//!   the whole reason for fixing the width.
//! - **There is no `infinity`.** An open end of a Period is spelled as "the
//!   bound is NULL and the other one is not", so that an absent Period (both
//!   NULL) matches nothing.
//! - **`ILIKE` becomes `LIKE`.** SQLite's `LIKE` is case-insensitive for ASCII
//!   only, but that is not what carries correctness here: every non-exact string
//!   comparison runs against the folded column, whose value came from Rust's
//!   `fold::fold` (M14.4). The engine's collation is not load-bearing.
//! - **Child-table and chained subqueries use `IN`, not correlated `EXISTS`
//!   (F-165, P6.4, M14.21).** SQLite evaluates correlated `EXISTS` by scanning
//!   the outer base table and probing child primary keys per row, bypassing
//!   search indexes on multi-target `OR` queries; `IN (SELECT …)` drives
//!   indexed `LIST SUBQUERY` / `MULTI-INDEX OR` plans instead.

use fhir_sqlite_map::fold::{fold, prefix_upper};
use fhir_sqlite_map::model::{ColTy, RelMap, ResourceMap, SearchDef, TargetKind};
use fhir_store::search::{
    ReferenceMatch, UtcFormat, classify_reference, cursor_comparison, date_prefix, date_range_utc,
    date_range_ymd, endless_range_pred, like_escape, num_prefix, numeric_pred, split_or,
    split_or_escaped, split_pipes, unescape,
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
    Ok(match &t.kind {
        // Decimals are stored as their lexical text (M3.6), which orders "10"
        // before "9"; sort them by magnitude, as the predicates compare them.
        TargetKind::Number { .. } | TargetKind::Quantity { .. } | TargetKind::Range { .. } => {
            format!("CAST(p.\"{col}\" AS REAL)")
        }
        _ => format!("p.\"{col}\""),
    })
}

/// `parts` joined by `op`, nested as a balanced tree. SQLite limits the depth of
/// an expression to 1,000, and a flat chain is as deep as it is long, so 999
/// values of one parameter were too many (`P6.3b`).
fn balanced(parts: &[String], op: &str) -> String {
    match parts {
        // Nothing to match. Without this arm the split below never ends.
        [] => "1 = 0".to_string(),
        [one] => format!("({one})"),
        [left, right] => format!("({left}{op}{right})"),
        _ => {
            let (left, right) = parts.split_at(parts.len() / 2);
            format!("({}{op}{})", balanced(left, op), balanced(right, op))
        }
    }
}

/// The most values one search may bind (`P6.3b`).
const MAX_BINDS: usize = 32766;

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
    // P6.3c: to SQLite a negative LIMIT means no limit at all, and a negative
    // OFFSET means zero. Every other engine refuses both, so here they are
    // refused before the engine can read them as "everything".
    if count < 0 || offset < 0 {
        return Err(StoreError::Unsupported(
            "search count and offset must not be negative".to_string(),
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
                    format!("p.\"id\" = ?{}", binds.len())
                })
                .collect();
            wheres.push(balanced(&ors, " OR "));
            continue;
        }
        if name == "_lastUpdated" {
            let mut ors = Vec::new();
            for v in split_or(value) {
                ors.push(date_pred_with(
                    "p.\"last_updated\"",
                    None,
                    &v,
                    DateStorage::LastUpdated,
                    None,
                    &mut binds,
                )?);
            }
            wheres.push(balanced(&ors, " OR "));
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
        where_clause = format!(" WHERE {}", balanced(&wheres, " AND "));
    }
    let count_sql = format!("SELECT count(*) {from}{where_clause}");
    let count_binds = binds.len();
    if let Some(after) = after_id {
        let op = cursor_comparison(sort).map_err(StoreError::Unsupported)?;
        binds.push(after.to_string());
        let pred = format!("p.\"id\" {op} ?{}", binds.len());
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
    // The `+` keeps SQLite from reading every row in id order to avoid a sort,
    // which it prefers to the `last_updated` index for an open range (M14.37).
    let id_col = if sort.is_empty() && params.iter().any(|(n, _)| n == "_lastUpdated") {
        "+p.\"id\""
    } else {
        "p.\"id\""
    };
    order.push(format!("{id_col} ASC"));
    sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    binds.push(count.to_string());
    sql.push_str(&format!(" LIMIT ?{}", binds.len()));
    binds.push(offset.to_string());
    sql.push_str(&format!(" OFFSET ?{}", binds.len()));
    // P6.3b: past this the engine fails with an error that reads as a database
    // fault. The count query's binds are a prefix of these.
    if binds.len() > MAX_BINDS {
        return Err(StoreError::Unsupported(format!(
            "search needs {} bound values; SQLite takes at most {MAX_BINDS}: \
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
            let cols = &rm.tables[fhir_sqlite_map::model::index(t.table)].cols;
            let ref_alias = if t.table == 0 {
                alias.to_string()
            } else {
                format!("c{d}")
            };
            let filter_sql = row_filter_sql(&ref_alias, &t.filter, cols, binds);
            binds.push(target_type.to_string());
            let ty_bind = binds.len();
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let prefix = match filter_sql {
                Some(f) => format!("{f} AND "),
                None => String::new(),
            };
            if t.table == 0 {
                ors.push(format!(
                    "({prefix}{alias}.\"{c_type}\" = ?{ty_bind} AND {alias}.\"{c_id}\" IN \
                     (SELECT {t_alias}.\"id\" FROM \"{schema}\".\"{tbase}\" {t_alias} WHERE {inner}))"
                ));
            } else {
                let tname = &rm.tables[fhir_sqlite_map::model::index(t.table)].name;
                ors.push(format!(
                    "{alias}.\"id\" IN (SELECT c{d}.\"rid\" FROM \"{schema}\".\"{tname}\" c{d} \
                     WHERE {prefix}c{d}.\"{c_type}\" = ?{ty_bind} AND c{d}.\"{c_id}\" IN \
                     (SELECT {t_alias}.\"id\" FROM \"{schema}\".\"{tbase}\" {t_alias} WHERE {inner}))"
                ));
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
            return Ok("1 = 0".to_string());
        }
        return Ok(balanced(&ors, " OR "));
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
                let cols = &rm.tables[fhir_sqlite_map::model::index(t.table)].cols;
                let pred = target_pred(def, t, v, modifier, cols, binds)?;
                let filter_sql = row_filter_sql("«c»", &t.filter, cols, binds);
                let combined = match filter_sql {
                    Some(f) => format!("({pred} AND {f})"),
                    None => pred,
                };
                let tname = &rm.tables[fhir_sqlite_map::model::index(t.table)].name;
                if t.table == 0 {
                    into.push(combined.replace("«c»", alias));
                } else {
                    let ca = format!("c{depth}x");
                    into.push(format!(
                    "{alias}.\"id\" IN (SELECT {ca}.\"rid\" FROM \"{schema}\".\"{tname}\" {ca} WHERE {})",
                    combined.replace("«c»", &ca)
                ));
                }
            }
        }
        if against.is_empty() {
            ors.append(&mut found);
        } else {
            ors.push(format!(
                "({} AND CASE WHEN {} THEN 1 ELSE 0 END = 0)",
                balanced(&found, " OR "),
                balanced(&against, " OR ")
            ));
        }
    }
    Ok(balanced(&ors, " OR "))
}

/// Is this column declared `ColTy::Bool`? A bare boolean token
/// (`active=true`) must bind `"1"`/`"0"`, not the literal words
/// `"true"`/`"false"` — SQLite's affinity rule only promotes a bound TEXT
/// value to NUMERIC when it *looks like* a number, so `active = ?` bound to
/// `"true"` compares the TEXT value `'true'` against the column's INTEGER
/// storage class and never matches, silently returning zero rows. Found
/// live: `active=true`, FHIR's own boolean-token spelling, matched nothing.
fn col_is_bool(cols: &[fhir_sqlite_map::model::Column], name: &str) -> bool {
    cols.iter()
        .any(|c| c.name == name && matches!(c.ty, fhir_sqlite_map::model::ColTy::Bool))
}

fn bool_token_as_bind(v: &str) -> &str {
    match v {
        "true" => "1",
        "false" => "0",
        other => other,
    }
}

fn row_filter_sql(
    alias: &str,
    filters: &[fhir_sqlite_map::model::RowFilter],
    cols: &[fhir_sqlite_map::model::Column],
    binds: &mut Vec<String>,
) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|f| {
            let v = if col_is_bool(cols, &f.col) {
                bool_token_as_bind(&f.value)
            } else {
                f.value.as_str()
            };
            binds.push(v.to_string());
            format!("{alias}.\"{}\" = ?{}", f.col, binds.len())
        })
        .collect();
    Some(parts.join(" AND "))
}

/// One predicate for one target and one value. Column references use the
/// placeholder «c» for the table alias.
fn target_pred(
    def: &SearchDef,
    t: &fhir_sqlite_map::model::SearchTarget,
    value: &str,
    modifier: Option<&str>,
    cols: &[fhir_sqlite_map::model::Column],
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    // P6.2g: `raw` for splitting at `|`, `value` with its escapes resolved.
    let raw = value;
    let unescaped = unescape(raw);
    let value = unescaped.as_str();
    let b = |binds: &mut Vec<String>, v: &str| {
        binds.push(v.to_string());
        format!("?{}", binds.len())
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
            // back to bare `LIKE`, which on SQLite is case-insensitive for ASCII
            // and nothing else — so "Muller" will not find "Müller". That is a
            // real narrowing, and it is why regenerating the map is the fix
            // rather than something to paper over here.
            let Some(n) = norm else {
                return match modifier {
                    Some("exact") => Ok(format!("{c} = {}", b(binds, value))),
                    Some("contains") => Ok(format!(
                        "{c} LIKE {} ESCAPE '\\'",
                        b(binds, &format!("%{}%", like_escape(value)))
                    )),
                    None | Some("text") => Ok(format!(
                        "{c} LIKE {} ESCAPE '\\'",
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
            let code_c = format!("«c».\"{code}\"");
            let code_is_bool = col_is_bool(cols, code);
            let parts = split_pipes(raw, 2);
            match parts.get(1).map(|cv| (parts[0].as_str(), cv.as_str())) {
                None => {
                    let v = if code_is_bool {
                        bool_token_as_bind(value)
                    } else {
                        value
                    };
                    Ok(format!("{code_c} = {}", b(binds, v)))
                }
                Some((sys, cv)) => {
                    let Some(sys_col) = system else {
                        // Bare-code element cannot match a system-qualified
                        // token unless the system part is empty.
                        return if sys.is_empty() {
                            let v = if code_is_bool {
                                bool_token_as_bind(cv)
                            } else {
                                cv
                            };
                            Ok(format!("{code_c} = {}", b(binds, v)))
                        } else {
                            Ok("FALSE".to_string())
                        };
                    };
                    let sys_c = format!("«c».\"{sys_col}\"");
                    if sys.is_empty() {
                        Ok(format!("({sys_c} IS NULL AND {code_c} = {})", b(binds, cv)))
                    } else if cv.is_empty() {
                        Ok(format!("{sys_c} = {}", b(binds, sys)))
                    } else {
                        Ok(format!(
                            "({sys_c} = {} AND {code_c} = {})",
                            b(binds, sys),
                            b(binds, cv)
                        ))
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi } => {
            let raw_lo_c = format!("«c».\"{lo}\"");
            let mut lo_c = raw_lo_c.clone();
            // The generator names a Period's sort column after the column
            // holding the submitted text, which keeps the stated precision.
            let end = hi.as_ref().map(|h| PeriodEnd {
                sort: format!("«c».\"{h}\""),
                text: h
                    .strip_suffix("_sort")
                    .filter(|raw| cols.iter().any(|c| c.name == *raw && c.ty == ColTy::Text))
                    .map(|raw| format!("«c».\"{raw}\"")),
            });
            let col_storage = if cols.iter().any(|c| c.name == *lo && c.ty == ColTy::Date) {
                DateStorage::Date
            } else {
                DateStorage::Timestamptz
            };
            let mut storage = col_storage;
            // A search value with a time is narrower than a day, so the stored
            // day is compared as the instant it starts (`P6.2i`). Cutting the
            // value to a day would widen it. Date-only searches compare the
            // column itself, which keeps its index.
            if storage == DateStorage::Date && date_prefix(value).1.contains('T') {
                lo_c = format!("({lo_c} || 'T00:00:00.000000Z')");
                storage = DateStorage::Timestamptz;
            }
            // A point value (`birthDate`) keeps its submitted text in the column
            // the sort column is named after; it says how much time the value
            // covers, which a Period end already uses.
            let point = if end.is_none() {
                lo.strip_suffix("_sort")
                    .filter(|raw| cols.iter().any(|c| c.name == *raw && c.ty == ColTy::Text))
                    .map(|raw| PointDate {
                        index_col: raw_lo_c,
                        col_storage,
                        text: format!("«c».\"{raw}\""),
                    })
            } else {
                None
            };
            date_pred_with(&lo_c, end.as_ref(), value, storage, point.as_ref(), binds)
        }
        TargetKind::Number { col } => {
            let (op, num) = num_prefix(value).map_err(|e| StoreError::Unsupported(e.into()))?;
            Ok(numeric_pred(
                &format!("CAST(«c».\"{col}\" AS REAL)"),
                op,
                num,
                |v| format!("CAST({} AS REAL)", b(binds, v)),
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
            let mut pred = numeric_pred(&format!("CAST(«c».\"{vcol}\" AS REAL)"), op, num, |v| {
                format!("CAST({} AS REAL)", b(binds, v))
            });
            if let (Some(sys), Some(sc)) = (sys.filter(|s| !s.is_empty()), system) {
                pred = format!("({pred} AND «c».\"{sc}\" = {})", b(binds, sys));
            }
            if let Some(u) = unit.filter(|s| !s.is_empty())
                && let Some(cc) = code
            {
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
            let c = format!("«c».\"{col}\"");
            match modifier {
                None => Ok(format!("{c} = {}", b(binds, value))),
                Some("below") => {
                    if value.is_empty() {
                        return Err(StoreError::Unsupported(
                            ":below requires a non-empty URI".to_string(),
                        ));
                    }
                    let range = |binds: &mut Vec<String>, pfx: &str| {
                        let lo = b(binds, pfx);
                        match prefix_upper(pfx) {
                            Some(hi) => format!("({c} >= {lo} AND {c} < {})", b(binds, &hi)),
                            None => format!("{c} >= {lo}"),
                        }
                    };
                    if value.ends_with('/') {
                        Ok(range(binds, value))
                    } else {
                        let eq_p = b(binds, value);
                        let pfx = format!("{value}/");
                        Ok(format!("({c} = {eq_p} OR {})", range(binds, &pfx)))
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
                let bound = fhir_sqlite_map::model::SearchTarget {
                    table: t.table,
                    kind: TargetKind::Quantity {
                        value: value.clone(),
                        system: system.clone(),
                        code: code.clone(),
                    },
                    filter: Vec::new(),
                };
                target_pred(def, &bound, v, None, cols, binds)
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
                    let mut disj = vec![format!("{bc} = 1")];
                    for p in present_cols {
                        disj.push(format!("«c».\"{p}\" IS NOT NULL"));
                    }
                    Ok(format!("({})", disj.join(" OR ")))
                }
                Some("false") => {
                    let mut conj = vec![format!("({bc} IS NULL OR {bc} = 0)")];
                    for p in present_cols {
                        conj.push(format!("«c».\"{p}\" IS NULL"));
                    }
                    Ok(format!("({})", conj.join(" AND ")))
                }
                _ => Ok("1 = 0".to_string()),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateStorage {
    /// `ColTy::Timestamptz` stored as UTC `YYYY-MM-DDTHH:MM:SS.ffffffZ`.
    Timestamptz,
    /// `ColTy::Date` stored as 10-char `YYYY-MM-DD`.
    Date,
    /// `p."last_updated"` stored by `render_utc_micros` as `YYYY-MM-DD HH:MM:SS.ffffff`.
    LastUpdated,
}

/// A partial-precision point-date column pair (indexed sort column + verbatim
/// text column) used to preserve F-119 containment while keeping a sound
/// year-floor lower bound on the index (`F-165`).
struct PointDate {
    /// Raw indexed sort column (`«c»."birth_date_sort"`), without any runtime `|| 'T...'` cast.
    index_col: String,
    /// Storage kind of `index_col` (`Date` or `Timestamptz`).
    col_storage: DateStorage,
    /// Verbatim text column (`«c»."birth_date"`).
    text: String,
}

fn year_floor_for(bound_val: &str, col_storage: DateStorage) -> String {
    let year = &bound_val[..4];
    match col_storage {
        DateStorage::Date => format!("{year}-01-01"),
        DateStorage::Timestamptz => format!("{year}-01-01T00:00:00.000000Z"),
        DateStorage::LastUpdated => format!("{year}-01-01 00:00:00.000000"),
    }
}

/// The end of a Period-capable date target.
struct PeriodEnd {
    /// Derived sort column: the *first* instant of the stated end.
    sort: String,
    /// The submitted text, which says how much time that end covers.
    text: Option<String>,
}

impl PeriodEnd {
    /// "The stated end covers that text": true when the end has year, month or
    /// day precision and its span includes, or lies after, the instant `x`.
    fn partial_reaches(text: &str, x: &str) -> String {
        format!("(length({text}) <= 10 AND {text} >= substr({x}, 1, length({text})))")
    }

    /// The end is present and some of the time it covers is at or after `x`.
    /// A `Period.end` of "2018-02" includes the whole of February.
    fn reaches(&self, x: &str) -> String {
        let sort = &self.sort;
        match &self.text {
            Some(t) => format!("({sort} >= {x} OR {})", Self::partial_reaches(t, x)),
            None => format!("{sort} >= {x}"),
        }
    }

    /// The end is present and everything it covers is before `x`.
    fn before(&self, x: &str) -> String {
        let sort = &self.sort;
        match &self.text {
            Some(t) => format!("({sort} < {x} AND NOT {})", Self::partial_reaches(t, x)),
            None => format!("{sort} < {x}"),
        }
    }
}

/// FHIR date comparison against a derived sort column (plus an end column
/// for Periods, where equality means overlap).
#[cfg(test)]
fn date_pred(
    lo_col: &str,
    hi_col: Option<&str>,
    value: &str,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    let end = hi_col.map(|h| PeriodEnd {
        sort: h.to_string(),
        text: None,
    });
    date_pred_with(
        lo_col,
        end.as_ref(),
        value,
        DateStorage::Timestamptz,
        None,
        binds,
    )
}

/// For a Period, a missing start is -infinity and a missing end +infinity, but
/// a Period with neither (the element is absent) matches no comparison, `ne`
/// included.
fn date_pred_with(
    lo_col: &str,
    end: Option<&PeriodEnd>,
    value: &str,
    storage: DateStorage,
    point_date: Option<&PointDate>,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    // A point value with year, month or day precision covers all of that span,
    // not only its first instant (F-119). `eq` means contained in the range.
    let point = match (end, point_date) {
        (None, Some(pd)) => Some((
            pd,
            PeriodEnd {
                sort: lo_col.to_string(),
                text: Some(pd.text.clone()),
            },
        )),
        _ => None,
    };
    let (prefix, v) = date_prefix(value);
    let Some((lo_val, hi_val)) = (match storage {
        DateStorage::Timestamptz => date_range_utc(v, UtcFormat::IsoZ),
        DateStorage::Date => date_range_ymd(v),
        DateStorage::LastUpdated => date_range_utc(v, UtcFormat::Space),
    }) else {
        return Err(StoreError::Unsupported("invalid date value".into()));
    };
    // Bind lazily: each comparison binds only the bound(s) it actually uses.
    let bind = |binds: &mut Vec<String>, v: &str| {
        binds.push(v.to_string());
        format!("?{}", binds.len())
    };
    // Starts before `x`; a Period with only an end started in the open past.
    let starts_before = |x: &str| match end {
        Some(e) => format!(
            "({lo_col} < {x} OR ({lo_col} IS NULL AND {} IS NOT NULL))",
            e.sort
        ),
        None => format!("{lo_col} < {x}"),
    };
    // Reaches `x`; a Period with only a start runs into the open future.
    let ends_at_or_after = |raw_val: &str, binds: &mut Vec<String>| match end {
        Some(e) => {
            let x = bind(binds, raw_val);
            format!(
                "({} OR ({} IS NULL AND {lo_col} IS NOT NULL))",
                e.reaches(&x),
                e.sort
            )
        }
        None => match &point {
            Some((pd, pe)) => {
                // Every partial date storing `YYYY...` starts at `>= YYYY-01-01`, so
                // conjoining the year floor preserves F-119 while exposing a sargable lower bound.
                let floor_b = bind(binds, &year_floor_for(raw_val, pd.col_storage));
                let x = bind(binds, raw_val);
                format!("({} >= {floor_b} AND {})", pd.index_col, pe.reaches(&x))
            }
            None => {
                let x = bind(binds, raw_val);
                format!("{lo_col} >= {x}")
            }
        },
    };
    let hi_val = match hi_val {
        Some(hi) => hi,
        // The range runs to the end of 9999, which no bound can follow (F-211).
        None => {
            let from_lo = || match end {
                Some(_) => ends_at_or_after(&lo_val, binds),
                None => format!("{lo_col} >= {}", bind(binds, &lo_val)),
            };
            let end_col = end.map(|e| e.sort.as_str());
            if let Some(sql) = endless_range_pred(prefix, lo_col, end_col, from_lo) {
                return Ok(sql);
            }
            // `lt`, `ge` and `eb` compare with the start only.
            String::new()
        }
    };
    Ok(match prefix {
        "eq" | "ne" => {
            let inner = match end {
                // Period overlap: starts before the range ends, ends after it
                // begins. The two arms are NULL, not true, for an absent
                // Period, so neither `eq` nor `ne` matches it.
                Some(e) => {
                    let hi_b = bind(binds, &hi_val);
                    let lo_b = bind(binds, &lo_val);
                    let reaches = e.reaches(&lo_b);
                    format!(
                        "(({lo_col} < {hi_b} AND ({} IS NULL OR {reaches})) \
                         OR ({lo_col} IS NULL AND {reaches}))",
                        e.sort
                    )
                }
                None => {
                    let lo_b = bind(binds, &lo_val);
                    let hi_b = bind(binds, &hi_val);
                    match point.as_ref().map(|(pd, _)| pd.text.as_str()) {
                        // Contained: it starts in the range and nothing it
                        // covers reaches the end of the range.
                        Some(t) => format!(
                            "({lo_col} >= {lo_b} AND {lo_col} < {hi_b} AND NOT {})",
                            PeriodEnd::partial_reaches(t, &hi_b)
                        ),
                        None => format!("({lo_col} >= {lo_b} AND {lo_col} < {hi_b})"),
                    }
                }
            };
            if prefix == "eq" {
                inner
            } else {
                format!("NOT {inner}")
            }
        }
        "lt" => starts_before(&bind(binds, &lo_val)),
        "le" => starts_before(&bind(binds, &hi_val)),
        "gt" => ends_at_or_after(&hi_val, binds),
        "ge" => ends_at_or_after(&lo_val, binds),
        "eb" => {
            let lo_b = bind(binds, &lo_val);
            match end {
                Some(e) => e.before(&lo_b),
                None => match &point {
                    Some((_, pe)) => pe.before(&lo_b),
                    None => format!("{lo_col} < {lo_b}"),
                },
            }
        }
        "sa" => {
            let hi_b = bind(binds, &hi_val);
            format!("{lo_col} >= {hi_b}")
        }
        other => {
            return Err(StoreError::Unsupported(format!(
                "unsupported date prefix {other:?}"
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use fhir_sqlite_map::model::{ColTy, Column, SearchTarget, SearchTy};
    use fhir_store::search::{date_bounds, precision_bounds};

    use super::*;

    fn def(code: &str, ty: SearchTy) -> SearchDef {
        SearchDef {
            code: code.to_string(),
            ty,
            targets: Vec::new(),
            note: None,
        }
    }

    fn col(name: &str, ty: ColTy) -> Column {
        Column {
            name: name.to_string(),
            ty,
            path: String::new(),
        }
    }

    fn pred(
        kind: TargetKind,
        value: &str,
        modifier: Option<&str>,
        cols: &[Column],
    ) -> Result<(String, Vec<String>), StoreError> {
        let target = SearchTarget {
            table: 0,
            kind,
            filter: Vec::new(),
        };
        let mut binds = Vec::new();
        let sql = target_pred(
            &def("test", SearchTy::Special),
            &target,
            value,
            modifier,
            cols,
            &mut binds,
        )?;
        Ok((sql, binds))
    }

    #[test]
    fn date_bounds_cover_every_fhir_precision_and_calendar_edge() {
        assert_eq!(
            date_bounds("2024"),
            Some((
                "2024-01-01T00:00:00Z".into(),
                Some("2025-01-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-12"),
            Some((
                "2024-12-01T00:00:00Z".into(),
                Some("2025-01-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-02-28"),
            Some((
                "2024-02-28T00:00:00Z".into(),
                Some("2024-02-29T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2023-02-28"),
            Some((
                "2023-02-28T00:00:00Z".into(),
                Some("2023-03-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-12-31"),
            Some((
                "2024-12-31T00:00:00Z".into(),
                Some("2025-01-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-01-02T03:04:05Z"),
            Some(("2024-01-02T03:04:05Z".into(), None))
        );
        assert_eq!(date_bounds("bad"), None);
        assert_eq!(date_bounds("2024-01-02 03:04:05Z"), None);

        assert_eq!(date_prefix("ge2024"), ("ge", "2024"));
        assert_eq!(date_prefix("2024"), ("eq", "2024"));
        assert_eq!(num_prefix("ne2.5").unwrap(), ("<>", "2.5"));
        // RCA-TEST-8: a malformed or non-finite number is refused by name, not
        // cast to 0 by the database.
        for bad in ["ap2.5", "abc", "", "eq", "inf", "NaN", "1e999", "2.5x"] {
            let err = num_prefix(bad).expect_err(bad);
            assert!(err.to_string().starts_with("invalid number value"), "{err}");
        }
    }

    #[test]
    fn date_predicates_bind_the_correct_interval_edges() {
        let cases = [
            (
                "2024",
                "(d >= ?1 AND d < ?2)",
                vec!["2024-01-01T00:00:00.000000Z", "2025-01-01T00:00:00.000000Z"],
            ),
            (
                "ne2024",
                "NOT (d >= ?1 AND d < ?2)",
                vec!["2024-01-01T00:00:00.000000Z", "2025-01-01T00:00:00.000000Z"],
            ),
            ("lt2024", "d < ?1", vec!["2024-01-01T00:00:00.000000Z"]),
            ("eb2024", "d < ?1", vec!["2024-01-01T00:00:00.000000Z"]),
            ("gt2024", "d >= ?1", vec!["2025-01-01T00:00:00.000000Z"]),
            ("sa2024", "d >= ?1", vec!["2025-01-01T00:00:00.000000Z"]),
            ("ge2024", "d >= ?1", vec!["2024-01-01T00:00:00.000000Z"]),
            ("le2024", "d < ?1", vec!["2025-01-01T00:00:00.000000Z"]),
        ];
        for (value, expected, expected_binds) in cases {
            let mut binds = Vec::new();
            assert_eq!(date_pred("d", None, value, &mut binds).unwrap(), expected);
            assert_eq!(binds, expected_binds);
        }

        // ColTy::Date uses 10-char YYYY-MM-DD bounds so `birthdate=2024-06-15` matches.
        let mut binds = Vec::new();
        assert_eq!(
            date_pred_with("b", None, "2024-06-15", DateStorage::Date, None, &mut binds).unwrap(),
            "(b >= ?1 AND b < ?2)"
        );
        assert_eq!(binds, ["2024-06-15", "2024-06-16"]);

        // `_lastUpdated` uses space-separated UTC bounds matching `render_utc_micros`.
        let mut binds = Vec::new();
        assert_eq!(
            date_pred_with(
                "p.\"last_updated\"",
                None,
                "2024-06-15",
                DateStorage::LastUpdated,
                None,
                &mut binds
            )
            .unwrap(),
            "(p.\"last_updated\" >= ?1 AND p.\"last_updated\" < ?2)"
        );
        assert_eq!(
            binds,
            ["2024-06-15 00:00:00.000000", "2024-06-16 00:00:00.000000"]
        );

        let mut binds = Vec::new();
        assert_eq!(
            date_pred("start", Some("finish"), "2024", &mut binds).unwrap(),
            "((start < ?1 AND (finish IS NULL OR finish >= ?2)) \
             OR (start IS NULL AND finish >= ?2))"
        );
        assert_eq!(
            binds,
            ["2025-01-01T00:00:00.000000Z", "2024-01-01T00:00:00.000000Z"]
        );
        let mut binds = Vec::new();
        assert_eq!(
            date_pred("start", Some("finish"), "eb2024", &mut binds).unwrap(),
            "finish < ?1"
        );
        assert_eq!(binds, ["2024-01-01T00:00:00.000000Z"]);
        let mut binds = Vec::new();
        assert_eq!(
            date_pred("start", Some("finish"), "sa2024", &mut binds).unwrap(),
            "start >= ?1"
        );
        assert_eq!(binds, ["2025-01-01T00:00:00.000000Z"]);
        let mut binds = Vec::new();
        assert!(
            date_pred("d", None, "ap2024", &mut binds)
                .unwrap_err()
                .to_string()
                .contains("unsupported date prefix")
        );
        assert!(
            date_pred("d", None, "nonsense", &mut Vec::new())
                .unwrap_err()
                .to_string()
                .contains("invalid date value")
        );
    }

    #[test]
    fn eq_uses_the_precision_of_the_query() {
        assert_eq!(
            precision_bounds("5.0"),
            Some(("4.95".into(), "5.05".into()))
        );
        assert_eq!(precision_bounds("5"), Some(("4.5".into(), "5.5".into())));
        assert_eq!(
            precision_bounds("5.00"),
            Some(("4.995".into(), "5.005".into()))
        );
        assert_eq!(
            precision_bounds("-0.5"),
            Some(("-0.55".into(), "-0.45".into()))
        );
        assert_eq!(precision_bounds("0"), Some(("-0.5".into(), "0.5".into())));
        assert_eq!(precision_bounds("1e3"), None);
    }

    #[test]
    fn typed_reference_targets_keep_their_restriction() {
        let patient_only = TargetKind::Reference {
            c_type: "t".into(),
            c_id: "i".into(),
            c_url: "u".into(),
            types: vec!["Patient".into()],
        };
        // A bare id is constrained to the allowed type, not matched alone.
        let (sql, binds) = pred(patient_only.clone(), "shared", None, &[]).unwrap();
        assert_eq!(sql, "(«c».\"t\" IN (?1) AND «c».\"i\" = ?2)");
        assert_eq!(binds, ["Patient", "shared"]);
        // An explicit other type can never match; the right one still does.
        assert_eq!(
            pred(patient_only.clone(), "Group/shared", None, &[])
                .unwrap()
                .0,
            "1 = 0"
        );
        assert_eq!(
            pred(patient_only.clone(), "x", Some("Group"), &[])
                .unwrap()
                .0,
            "1 = 0"
        );
        assert!(
            pred(patient_only, "Patient/shared", None, &[])
                .unwrap()
                .0
                .contains("AND")
        );
    }

    #[test]
    fn modifiers_are_refused_where_they_would_be_ignored() {
        // `status:not=x` must not run as `status=x` (clinical-safety audit).
        let token = TargetKind::Token {
            system: None,
            code: "code".into(),
        };
        for m in ["not", "text", "missing"] {
            let err = pred(token.clone(), "final", Some(m), &[]).unwrap_err();
            assert!(err.to_string().contains("unsupported modifier"), "{m}");
        }
        assert!(pred(token, "final", None, &[]).is_ok());
    }

    #[test]
    fn string_token_number_and_uri_targets_preserve_fhir_semantics() {
        let string = TargetKind::Str {
            col: "value".into(),
            norm: Some("value_norm".into()),
        };
        assert_eq!(
            pred(string.clone(), "Müller", None, &[]).unwrap(),
            (
                "(«c».\"value_norm\" >= ?1 AND «c».\"value_norm\" < ?2)".into(),
                vec!["muller".into(), "mulles".into()]
            )
        );
        assert_eq!(
            pred(string.clone(), "50%_\\", Some("contains"), &[]).unwrap(),
            (
                "«c».\"value_norm\" LIKE ?1 ESCAPE '\\'".into(),
                vec!["%50\\%\\_\\\\%".into()]
            )
        );
        assert_eq!(
            pred(string.clone(), "Case", Some("exact"), &[]).unwrap(),
            ("«c».\"value\" = ?1".into(), vec!["Case".into()])
        );
        assert!(pred(string, "x", Some("missing"), &[]).is_err());

        let legacy = TargetKind::Str {
            col: "value".into(),
            norm: None,
        };
        assert_eq!(
            pred(legacy.clone(), "x", Some("text"), &[]).unwrap().1,
            ["x%"]
        );
        assert_eq!(
            pred(legacy.clone(), "x", Some("contains"), &[]).unwrap().1,
            ["%x%"]
        );
        assert_eq!(pred(legacy, "x", Some("exact"), &[]).unwrap().1, ["x"]);

        let token = TargetKind::Token {
            system: Some("system".into()),
            code: "code".into(),
        };
        assert_eq!(pred(token.clone(), "code", None, &[]).unwrap().1, ["code"]);
        assert_eq!(
            pred(token.clone(), "sys|code", None, &[]).unwrap().1,
            ["sys", "code"]
        );
        assert_eq!(pred(token.clone(), "|code", None, &[]).unwrap().1, ["code"]);
        assert_eq!(pred(token, "sys|", None, &[]).unwrap().1, ["sys"]);

        let bare = TargetKind::Token {
            system: None,
            code: "active".into(),
        };
        let cols = [col("active", ColTy::Bool)];
        assert_eq!(pred(bare.clone(), "true", None, &cols).unwrap().1, ["1"]);
        assert_eq!(pred(bare.clone(), "false", None, &cols).unwrap().1, ["0"]);
        assert_eq!(pred(bare.clone(), "|yes", None, &cols).unwrap().1, ["yes"]);
        assert_eq!(pred(bare, "sys|yes", None, &cols).unwrap().0, "FALSE");

        for (value, op, number) in [
            ("lt2", "<", "2"),
            ("gt2", ">", "2"),
            ("ge2", ">=", "2"),
            ("le2", "<=", "2"),
        ] {
            let (sql, binds) =
                pred(TargetKind::Number { col: "n".into() }, value, None, &[]).unwrap();
            assert!(sql.contains(&format!(" AS REAL) {op} CAST(")));
            assert_eq!(binds, [number]);
        }
        // `eq` widens to the precision interval: 2 means [1.5, 2.5).
        let (sql, binds) = pred(TargetKind::Number { col: "n".into() }, "2", None, &[]).unwrap();
        assert!(sql.contains(" >= CAST(?1 AS REAL)") && sql.contains(" < CAST(?2 AS REAL)"));
        assert_eq!(binds, ["1.5", "2.5"]);
        assert_eq!(
            pred(TargetKind::Uri { col: "url".into() }, "urn:test", None, &[]).unwrap(),
            ("«c».\"url\" = ?1".into(), vec!["urn:test".into()])
        );
        assert_eq!(
            pred(
                TargetKind::Date {
                    lo: "start".into(),
                    hi: Some("finish".into()),
                },
                "ge2024",
                None,
                &[],
            )
            .unwrap()
            .1,
            ["2024-01-01T00:00:00.000000Z"]
        );
    }

    #[test]
    fn quantity_and_reference_targets_cover_qualified_and_absolute_forms() {
        let quantity = TargetKind::Quantity {
            value: "value".into(),
            system: Some("system".into()),
            code: Some("code".into()),
        };
        assert_eq!(
            pred(quantity.clone(), "ge5|UCUM|mg", None, &[]).unwrap().1,
            ["5", "UCUM", "mg"]
        );
        assert_eq!(
            pred(quantity, "5||mg", None, &[]).unwrap().1,
            ["4.5", "5.5", "mg"]
        );
        let (sql, binds) = pred(
            TargetKind::Quantity {
                value: "value".into(),
                system: None,
                code: Some("code".into()),
            },
            "5||mg",
            None,
            &[],
        )
        .unwrap();
        assert!(sql.contains("\"code\" = ?3"));
        assert_eq!(binds, ["4.5", "5.5", "mg"]);
        assert_eq!(
            pred(
                TargetKind::Quantity {
                    value: "value".into(),
                    system: None,
                    code: None,
                },
                "5||mg",
                None,
                &[],
            )
            .unwrap()
            .1,
            ["4.5", "5.5"]
        );
        assert_eq!(
            pred(
                TargetKind::Quantity {
                    value: "value".into(),
                    system: None,
                    code: None,
                },
                "5",
                None,
                &[],
            )
            .unwrap()
            .1,
            ["4.5", "5.5"]
        );

        let reference = TargetKind::Reference {
            c_type: "ref_type".into(),
            c_id: "ref_id".into(),
            c_url: "ref_url".into(),
            types: Vec::new(),
        };
        assert_eq!(
            pred(reference.clone(), "Patient/7", None, &[]).unwrap().1,
            ["Patient", "7"]
        );
        assert_eq!(
            pred(reference.clone(), "7", Some("Patient"), &[])
                .unwrap()
                .1,
            ["Patient", "7"]
        );
        assert_eq!(pred(reference.clone(), "7", None, &[]).unwrap().1, ["7"]);
        assert_eq!(
            pred(reference.clone(), "https://example.test/p/7", None, &[])
                .unwrap()
                .1,
            ["https://example.test/p/7"]
        );
        assert_eq!(
            pred(reference.clone(), "urn:uuid:7", None, &[]).unwrap().1,
            ["urn:uuid:7"]
        );
        assert_eq!(
            pred(reference, "#contained", None, &[]).unwrap().1,
            ["#contained"]
        );
    }

    #[test]
    fn compiled_queries_cover_filters_sort_cursor_and_reference_chains() {
        let map = RelMap::bundled("r5").expect("bundled R5 map");
        let patient = &map.resources["Patient"];
        let query = build_search_sql(
            &map,
            patient,
            &[
                ("_id".into(), "a,b".into()),
                ("_lastUpdated".into(), "ge2024".into()),
                ("active".into(), "true".into()),
                ("family:contains".into(), "Müller".into()),
            ],
            25,
            10,
            &[SortKey {
                code: "_id".into(),
                descending: true,
            }],
            Some("cursor"),
        )
        .unwrap();
        assert!(query.sql.contains("p.\"id\" = ?1 OR p.\"id\" = ?2"));
        assert!(query.sql.contains("p.\"id\" < ?"));
        assert!(
            query
                .sql
                .contains("ORDER BY p.\"id\" DESC NULLS LAST, p.\"id\" ASC")
        );
        assert!(!query.count_sql.contains("cursor"));
        assert_eq!(query.count_binds + 3, query.binds.len());
        assert_eq!(
            &query.binds[query.binds.len() - 3..],
            ["cursor", "25", "10"]
        );

        let observation = &map.resources["Observation"];
        let chained = build_search_sql(
            &map,
            observation,
            &[("subject:Patient.family".into(), "Smith".into())],
            10,
            0,
            &[],
            None,
        )
        .unwrap();
        assert!(chained.sql.contains("subject_ref_type"));
        assert!(chained.sql.contains("patient"));
        assert_eq!(chained.binds.first().unwrap(), "Patient");
    }

    #[test]
    fn unsupported_queries_fail_instead_of_silently_broadening_results() {
        let map = RelMap::bundled("r5").expect("bundled R5 map");
        let patient = &map.resources["Patient"];
        for params in [
            vec![("unknown".into(), "x".into())],
            vec![("general-practitioner.name".into(), "x".into())],
            vec![("general-practitioner:Unknown.name".into(), "x".into())],
            vec![("family:Patient.name".into(), "x".into())],
            vec![(
                "general-practitioner:Practitioner.organization:Organization.name".into(),
                "x".into(),
            )],
        ] {
            assert!(
                build_search_sql(&map, patient, &params, 10, 0, &[], None).is_err(),
                "{params:?}"
            );
        }
        // Uncompiled search parameter (no targets in R5 Observation).
        let obs = &map.resources["Observation"];
        assert!(
            build_search_sql(
                &map,
                obs,
                &[("value-canonical".into(), "http://example.org".into())],
                10,
                0,
                &[],
                None,
            )
            .is_err(),
            "Observation.value-canonical is uncompiled"
        );

        assert!(
            build_search_sql(
                &map,
                patient,
                &[],
                10,
                0,
                &[SortKey {
                    code: "unknown".into(),
                    descending: false
                }],
                None,
            )
            .is_err()
        );
        assert!(
            build_search_sql(
                &map,
                patient,
                &[],
                10,
                0,
                &[SortKey {
                    code: "family".into(),
                    descending: false
                }],
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn remaining_sort_chain_and_predicate_edges_are_explicit() {
        let map = RelMap::bundled("r5").expect("bundled R5 map");
        let patient = &map.resources["Patient"];

        assert_eq!(
            sort_col(
                patient,
                &SortKey {
                    code: "_id".into(),
                    descending: false,
                },
            )
            .unwrap(),
            "p.\"id\""
        );

        let mut sortable = patient.clone();
        for (code, kind, expected) in [
            (
                "quantity-sort",
                TargetKind::Quantity {
                    value: "quantity_value".into(),
                    system: None,
                    code: None,
                },
                "CAST(p.\"quantity_value\" AS REAL)",
            ),
            (
                "reference-sort",
                TargetKind::Reference {
                    c_type: "reference_type".into(),
                    c_id: "reference_id".into(),
                    c_url: "reference_url".into(),
                    types: Vec::new(),
                },
                "p.\"reference_id\"",
            ),
        ] {
            sortable.search.push(SearchDef {
                code: code.into(),
                ty: SearchTy::Special,
                targets: vec![SearchTarget {
                    table: 0,
                    kind,
                    filter: Vec::new(),
                }],
                note: None,
            });
            assert_eq!(
                sort_col(
                    &sortable,
                    &SortKey {
                        code: code.into(),
                        descending: false,
                    },
                )
                .unwrap(),
                expected
            );
        }

        let cursor_only = build_search_sql(&map, patient, &[], 1, 0, &[], Some("p0")).unwrap();
        assert!(cursor_only.sql.contains(" WHERE p.\"id\" > ?1"));

        let practitioner_chain = build_search_sql(
            &map,
            patient,
            &[(
                "general-practitioner:Practitioner.name".into(),
                "Smith".into(),
            )],
            10,
            0,
            &[],
            None,
        )
        .unwrap();
        assert!(practitioner_chain.sql.contains("IN (SELECT c0.\"rid\""));
        assert!(!practitioner_chain.sql.contains("EXISTS"));

        assert!(
            build_search_sql(
                &map,
                patient,
                &[("missing:Patient.name".into(), "x".into())],
                10,
                0,
                &[],
                None,
            )
            .is_err()
        );

        let legacy = TargetKind::Str {
            col: "value".into(),
            norm: None,
        };
        assert!(pred(legacy, "x", Some("unsupported"), &[]).is_err());
        let folded = TargetKind::Str {
            col: "value".into(),
            norm: Some("value_norm".into()),
        };
        assert_eq!(pred(folded, "", None, &[]).unwrap().1, [""]);
        assert_eq!(bool_token_as_bind("other"), "other");
        assert_eq!(num_prefix("eq2.5").unwrap(), ("=", "2.5"));
    }

    #[test]
    fn remaining_date_edges_cover_periods_seconds_and_month_shapes() {
        for (value, expected) in [
            (
                "gt2024",
                "(finish >= ?1 OR (finish IS NULL AND start IS NOT NULL))",
            ),
            (
                "lt2024",
                "(start < ?1 OR (start IS NULL AND finish IS NOT NULL))",
            ),
        ] {
            let mut binds = Vec::new();
            assert_eq!(
                date_pred("start", Some("finish"), value, &mut binds).unwrap(),
                expected
            );
        }

        let mut binds = Vec::new();
        assert_eq!(
            date_pred("instant", None, "2024-01-02T03:04:05Z", &mut binds).unwrap(),
            "(instant >= ?1 AND instant < ?2)"
        );
        assert_eq!(
            binds,
            ["2024-01-02T03:04:05.000000Z", "2024-01-02T03:04:06.000000Z"]
        );

        // Offset timestamps normalize to UTC so lexical ordering is chronological.
        let mut binds = Vec::new();
        assert_eq!(
            date_pred("instant", None, "2024-06-15T01:00:00+02:00", &mut binds).unwrap(),
            "(instant >= ?1 AND instant < ?2)"
        );
        assert_eq!(
            binds,
            ["2024-06-14T23:00:00.000000Z", "2024-06-14T23:00:01.000000Z"]
        );

        assert_eq!(
            fhir_store::search::date_bounds("2024-04"),
            Some((
                "2024-04-01T00:00:00Z".into(),
                Some("2024-05-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            fhir_store::search::date_bounds("2024-04-30"),
            Some((
                "2024-04-30T00:00:00Z".into(),
                Some("2024-05-01T00:00:00Z".into())
            ))
        );
        assert_eq!(fhir_store::search::date_bounds("2024-13-01"), None);
        assert_eq!(fhir_store::search::date_bounds("2024-04-31"), None);
        assert_eq!(fhir_store::search::date_bounds("2024/04"), None);
        assert_eq!(fhir_store::search::date_bounds("2024-13"), None);
        assert_eq!(fhir_store::search::date_bounds("2024/04/30"), None);

        // `url:below` generates exact + case-sensitive range predicates and refuses empty values.
        let map = fhir_sqlite_map::model::RelMap::bundled("r5").expect("bundled map");
        let vs = &map.resources["ValueSet"];
        let q = build_search_sql(
            &map,
            vs,
            &[("url:below".into(), "http://example.org/vs".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("url:below");
        assert!(q.sql.contains("p.\"url\" = ?1 OR"));
        assert!(
            build_search_sql(
                &map,
                vs,
                &[("url:below".into(), "".into())],
                10,
                0,
                &[],
                None,
            )
            .is_err()
        );
    }
}
