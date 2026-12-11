//! Search-query construction for SQL Server (spec section 14, T64).
//!
//! Forked from the MySQL builder (itself forked from the inherited PostgreSQL
//! one) rather than shared with either: the ports are independent by design
//! (M14.0a), and parameterising one builder at every point the dialects
//! differ would be more coupling than any engine gains.
//!
//! What differs, and why:
//!
//! - **Placeholders are numbered `@P1, @P2, …`**, not `?`. `mssql` binds
//!   positionally regardless of the name printed in the SQL text, but every
//!   value pushed to `binds` still needs a distinct token to reference at its
//!   position in that text, so the placeholder is generated from the bind
//!   vector's length at the moment each value is pushed (`bind()` below) —
//!   never a hand-maintained counter, which would drift the instant a branch
//!   pushes zero or two binds instead of one.
//! - **Identifiers are bracket-quoted** (`M14.5`): `"` is a string delimiter
//!   here unless the session has `QUOTED_IDENTIFIER ON`, which is session
//!   state a query must not depend on.
//! - **Paging is `OFFSET … ROWS FETCH NEXT … ROWS ONLY`** (`M14.22`), not
//!   `LIMIT`.
//! - **`NULLS LAST` does not exist** (`M14.23`). MySQL emulates it with
//!   1-argument `ISNULL(col)`, which returns 0/1; T-SQL's `ISNULL` is strictly
//!   2-argument (`ISNULL(col, replacement)`), so the same trick is spelled
//!   `CASE WHEN col IS NULL THEN 1 ELSE 0 END` instead.
//! - **Numbers compare as `FLOAT`, never `DECIMAL`** (`M14.8`). The column
//!   holds the exact lexical form (`M3.6`), and text compares lexicographically
//!   — under which "9" > "10" — so a search comparison still needs a numeric
//!   cast. `DECIMAL(38, n)` has a fixed declared scale and both loses the
//!   comparison's own precision at the boundary and is what `M14.8` names
//!   outright; `FLOAT` has no declared scale to lose, the same reasoning the
//!   SQLite fork gives for `REAL` over `DECIMAL`.
//! - **No boolean literal.** T-SQL has no bare `TRUE`/`FALSE` on this port's
//!   floor (`M14.3`: SQL Server 2016). An always-false predicate is spelled
//!   `1 = 0`.
//! - **Dates need no cast.** They are `DATETIME2(6)`, and the bound value is
//!   the same fixed-width UTC text the store writes, which SQL Server coerces
//!   correctly through its usual type-precedence rules.
//! - **`ILIKE` becomes `LIKE`.** Correctness does not rest on the engine's
//!   collation: every non-exact string comparison runs against the folded
//!   column whose value came from Rust's `fold::fold` (M14.5-shared / P6.6).
//! - **Token `system`/`code` columns are `NVARCHAR(MAX)` and scan** (`M14.16`).
//!   Bounded/checksum adjuncts (`U1`–`U10`) exist in the generated map for
//!   `string` search parameters but are not wired into `TargetKind` at all —
//!   no port queries them yet — so this builder does not either; a Token
//!   comparison against a `Text` column is correct and unindexed, not broken.

use fhir_mssql_map::fold::{fold, prefix_upper};
use fhir_mssql_map::model::{ColTy, RelMap, ResourceMap, SearchDef, TargetKind};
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

fn quote_ident(s: &str) -> String {
    format!("[{}]", s.replace(']', "]]"))
}

/// The most values one statement may bind (`M14.42`): 2,100 parameters, less the
/// two `sp_executesql` takes for itself.
const MAX_BINDS: usize = 2098;

/// Push a value and return the `@Pn` placeholder for its position.
fn bind(binds: &mut Vec<String>, v: &str) -> String {
    binds.push(v.to_string());
    format!("@P{}", binds.len())
}

/// Equality of two strings, trailing spaces included (P6.2c): SQL Server's `=`
/// pads the shorter side whatever the collation.
fn exact(col: &str, placeholder: &str) -> String {
    format!("({col} = {placeholder} AND DATALENGTH({col}) = DATALENGTH({placeholder}))")
}

/// [`like_escape`] plus `[`, which T-SQL `LIKE` (alone among the six engines)
/// reads as the start of a character class.
fn like_literal(v: &str) -> String {
    like_escape(v).replace('[', "\\[")
}

/// Resolve a sort key to a base-table column. Sorting on child-table
/// parameters is not supported (kept honest with an error, not a wrong
/// order).
fn sort_col(rm: &ResourceMap, key: &SortKey) -> Result<String, StoreError> {
    if key.code == "_id" {
        return Ok("p.[id]".to_string());
    }
    if key.code == "_lastUpdated" {
        return Ok("p.[last_updated]".to_string());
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
        // Numbers are stored as their lexical text (`M3.6`), under which "10"
        // sorts before "9": order by the same cast filtering compares with.
        TargetKind::Number { col } | TargetKind::Quantity { value: col, .. } => {
            return Ok(format!("CAST(p.{} AS FLOAT)", quote_ident(col)));
        }
        TargetKind::Str { col, .. }
        | TargetKind::Uri { col }
        | TargetKind::Token { code: col, .. }
        | TargetKind::Date { lo: col, .. } => col,
        TargetKind::Reference { c_id, .. } => c_id,
    };
    Ok(format!("p.{}", quote_ident(col)))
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
    // P6.3c: a negative page is refused here rather than handed to the
    // engine, where its meaning differs by dialect (SQLite reads LIMIT -1 as
    // no limit at all; F-171).
    if count < 0 || offset < 0 {
        return Err(StoreError::Unsupported(
            "search count and offset must not be negative".to_string(),
        ));
    }
    let schema = quote_ident(&map.schema);
    let base = quote_ident(&rm.base_table().name);
    let from = format!("FROM {schema}.{base} p");
    let mut sql = format!("SELECT p.[id] {from}");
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
                .iter()
                .map(|v| exact("p.[id]", &bind(&mut binds, v)))
                .collect();
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        if name == "_lastUpdated" {
            let mut ors = Vec::new();
            for v in split_or(value) {
                ors.push(date_pred("p.[last_updated]", None, None, &v, &mut binds)?);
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
    let count_sql = format!("SELECT COUNT(*) {from}{where_clause}");
    let count_binds = binds.len();
    if let Some(after) = after_id {
        let op = cursor_comparison(sort).map_err(StoreError::Unsupported)?;
        let pred = format!("p.[id] {op} {}", bind(&mut binds, after));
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
        // T-SQL's ISNULL is 2-argument; the CASE spells the same "nulls sort
        // after values under either direction" MySQL gets from 1-arg ISNULL.
        order.push(format!(
            "CASE WHEN {col} IS NULL THEN 1 ELSE 0 END, {col} {}",
            if key.descending { "DESC" } else { "ASC" }
        ));
    }
    // The tiebreaker is only appended when no caller-supplied key already
    // sorts by `_id`: unlike MySQL, `ORDER BY` on this engine rejects a
    // column named twice ("A column has been specified more than once in
    // the order by list") rather than tolerating the redundancy — found by
    // running a `_id`-sorted search live, which MySQL's own test for the
    // shared builder could not have caught.
    if !sort.iter().any(|k| k.code == "_id") {
        order.push("p.[id] ASC".to_string());
    }
    if count <= 0 {
        // SQL Server rejects `FETCH NEXT 0 ROWS ONLY` (Msg 10744); FHIR
        // `_count=0` (e.g. `_summary=count`) is valid and must return 0 rows
        // while keeping `count_sql` intact.
        let empty = if where_clause.is_empty() {
            " WHERE 1 = 0"
        } else {
            " AND 1 = 0"
        };
        sql.push_str(empty);
        sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
        sql.push_str(" OFFSET 0 ROWS FETCH NEXT 1 ROWS ONLY");
    } else {
        sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
        // Inlined, not bound: both are Rust `i64` supplied by this store's own
        // caller, never SQL text, so `Display` on an integer cannot inject
        // anything — and it sidesteps needing `OFFSET`/`FETCH` to resolve an
        // `NVARCHAR`-typed parameter to an integer, which T-SQL does not
        // guarantee the way it does for a `CAST` or a typed column comparison.
        sql.push_str(&format!(
            " OFFSET {offset} ROWS FETCH NEXT {count} ROWS ONLY"
        ));
    }
    // M14.42: the server refuses a longer list, with an error that reads as a
    // database fault. Checked here, where the count query's binds are a prefix
    // of these, so one check covers both statements.
    if binds.len() > MAX_BINDS {
        return Err(StoreError::Unsupported(format!(
            "search needs {} bound values; SQL Server takes at most {MAX_BINDS}: \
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
    let schema = quote_ident(&map.schema);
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
        let tbase = quote_ident(&target_rm.base_table().name);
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
                let tname = quote_ident(&rm.tables[fhir_mssql_map::model::index(t.table)].name);
                (
                    format!("c{d}"),
                    Some(format!(
                        "EXISTS (SELECT 1 FROM {schema}.{tname} c{d} \
                         WHERE c{d}.[rid] = {alias}.[id] AND "
                    )),
                )
            };
            let ty_p = bind(binds, target_type);
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let target_id = format!("{ref_alias}.{}", quote_ident(c_id));
            let joined = exact(&format!("{t_alias}.[id]"), &target_id);
            let core = format!(
                "({ref_alias}.{} = {ty_p} AND EXISTS (SELECT 1 FROM \
                 {schema}.{tbase} {t_alias} WHERE {joined} AND {inner}))",
                quote_ident(c_type),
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
            return Ok("1 = 0".to_string());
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
    // P6.2g: left escaped, because a token or quantity splits it further.
    for v in split_or_escaped(value) {
        for t in &def.targets {
            let end_text = period_end_text(rm, t);
            let cols = &rm.tables[fhir_mssql_map::model::index(t.table)].cols;
            let pred = target_pred(def, t, end_text, cols, v, modifier, binds)?;
            let tname = quote_ident(&rm.tables[fhir_mssql_map::model::index(t.table)].name);
            if t.table == 0 {
                ors.push(pred.replace("«c»", alias));
            } else {
                let ca = format!("c{depth}x");
                ors.push(format!(
                    "EXISTS (SELECT 1 FROM {schema}.{tname} {ca} WHERE {ca}.[rid] = {alias}.[id] AND {})",
                    pred.replace("«c»", &ca)
                ));
            }
        }
    }
    Ok(format!("({})", ors.join(" OR ")))
}

/// The lexical column behind a Period target's end sort column: the one that
/// still says how precise the stated end was. The generator adds both under
/// the same element path.
fn period_end_text<'a>(
    rm: &'a ResourceMap,
    t: &fhir_mssql_map::model::SearchTarget,
) -> Option<&'a str> {
    // A Period's end, or the value itself for a point date (F-119).
    let TargetKind::Date { lo, hi } = &t.kind else {
        return None;
    };
    let hi = hi.as_ref().unwrap_or(lo);
    let cols = &rm.tables[fhir_mssql_map::model::index(t.table)].cols;
    let sort = cols.iter().find(|c| &c.name == hi)?;
    cols.iter()
        .find(|c| c.path == sort.path && c.ty == ColTy::Text)
        .map(|c| c.name.as_str())
}

/// The last instant a Period's stated end covers. The sort column holds the
/// *first* instant of a partial value (`2018-02` → 1 February 00:00), but the
/// end of a Period includes the whole of the precision it was written to. The
/// lexical length gives that precision; longer values are full instants.
/// Year 9999 is answered directly, because `DATEADD` past it is an error.
fn period_end_sql(sort_col: &str, text_col: &str) -> String {
    let last = |unit: &str| format!("DATEADD(microsecond, -1, DATEADD({unit}, 1, {sort_col}))");
    format!(
        "CASE WHEN LEN({text_col}) > 10 THEN {sort_col} \
         WHEN {sort_col} >= '9999-01-01' THEN '9999-12-31T23:59:59.999999' \
         WHEN LEN({text_col}) = 4 THEN {} \
         WHEN LEN({text_col}) = 7 THEN {} \
         ELSE {} END",
        last("year"),
        last("month"),
        last("day")
    )
}

/// One predicate for one target and one value. Column references use the
/// placeholder «c» for the table alias.
fn target_pred(
    def: &SearchDef,
    t: &fhir_mssql_map::model::SearchTarget,
    end_text: Option<&str>,
    cols: &[fhir_mssql_map::model::Column],
    value: &str,
    modifier: Option<&str>,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    // P6.2g: `raw` for splitting at `|`, `value` with its escapes resolved.
    let raw = value;
    let unescaped = unescape(raw);
    let value = unescaped.as_str();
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
            let c = format!("«c».{}", quote_ident(col));
            // `:exact` is defined as the literal string, so it compares the
            // stored value. Everything else is case- and accent-insensitive
            // and compares the folded companion column, folding the search
            // term with the same function that produced it (P6.6). Maps
            // generated before folding existed have no companion column;
            // fall back to bare `LIKE`, which under this column's default
            // collation is case- and accent-insensitive but not the same
            // fold Rust applies. Regenerating the map is the fix, not
            // papering over it here.
            let Some(n) = norm else {
                return match modifier {
                    Some("exact") => Ok(exact(&c, &bind(binds, value))),
                    Some("contains") => Ok(format!(
                        "{c} LIKE {} ESCAPE '\\'",
                        bind(binds, &format!("%{}%", like_literal(value)))
                    )),
                    None | Some("text") => Ok(format!(
                        "{c} LIKE {} ESCAPE '\\'",
                        bind(binds, &format!("{}%", like_literal(value)))
                    )),
                    Some(m) => Err(StoreError::Unsupported(format!(
                        "unsupported modifier :{m}"
                    ))),
                };
            };
            let nc = format!("«c».{}", quote_ident(n));
            let folded = fold(value);
            match modifier {
                Some("exact") => Ok(exact(&c, &bind(binds, value))),
                Some("contains") => Ok(format!(
                    "{nc} LIKE {} ESCAPE '\\'",
                    bind(binds, &format!("%{}%", like_literal(&folded)))
                )),
                None | Some("text") => {
                    // A range scan rather than `LIKE $1 + '%'`: a bound
                    // parameter defeats prefix extraction from `LIKE` under a
                    // generic plan, so `>=`/`<` against the binary-collation
                    // column is what actually seeks the index.
                    let lo = bind(binds, &folded);
                    let range = match prefix_upper(&folded) {
                        Some(hi) => format!("({nc} >= {lo} AND {nc} < {})", bind(binds, &hi)),
                        // Empty term, or a term at the top of the codepoint
                        // range: only the lower bound constrains anything.
                        None => format!("{nc} >= {lo}"),
                    };
                    // The range compares with padding, so a term ending in a
                    // space needs `LIKE`, which does not pad (P6.2c).
                    Ok(if folded.ends_with(' ') {
                        let like = bind(binds, &format!("{}%", like_literal(&folded)));
                        format!("({range} AND {nc} LIKE {like} ESCAPE '\\')")
                    } else {
                        range
                    })
                }
                Some(m) => Err(StoreError::Unsupported(format!(
                    "unsupported modifier :{m}"
                ))),
            }
        }
        TargetKind::Token { system, code } => {
            let code_c = format!("«c».{}", quote_ident(code));
            // A boolean token is a `BIT` column, which has no length to compare.
            let is_bit = cols
                .iter()
                .any(|c| c.name == *code && c.ty == fhir_mssql_map::model::ColTy::Bool);
            let code_is = |v: &str, binds: &mut Vec<String>| {
                let p = bind(binds, v);
                if is_bit {
                    format!("{code_c} = {p}")
                } else {
                    exact(&code_c, &p)
                }
            };
            let parts = split_pipes(raw, 2);
            match parts.get(1).map(|cv| (parts[0].as_str(), cv.as_str())) {
                None => Ok(code_is(value, binds)),
                Some((sys, cv)) => {
                    let Some(sys_col) = system else {
                        // Bare-code element cannot match a system-qualified
                        // token unless the system part is empty.
                        return if sys.is_empty() {
                            Ok(code_is(cv, binds))
                        } else {
                            Ok("1 = 0".to_string())
                        };
                    };
                    let sys_c = format!("«c».{}", quote_ident(sys_col));
                    if sys.is_empty() {
                        Ok(format!("({sys_c} IS NULL AND {})", code_is(cv, binds)))
                    } else if cv.is_empty() {
                        Ok(exact(&sys_c, &bind(binds, sys)))
                    } else {
                        let system_is = exact(&sys_c, &bind(binds, sys));
                        Ok(format!("({system_is} AND {})", code_is(cv, binds)))
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } => {
            let base_lo = format!("«c».{}", quote_ident(lo));
            let lo_is_date = cols
                .iter()
                .any(|c| c.name == *lo && c.ty == fhir_mssql_map::model::ColTy::Date);
            // Compared with a `DATE`, a value with a time is cut to a day,
            // which widens it. Compare the instant the day starts (`P6.2i`).
            // A date-only search compares the column itself, keeping its index.
            let lo_c = if hi.is_none() && lo_is_date && date_prefix(value).1.contains('T') {
                format!("CAST({base_lo} AS DATETIME2(6))")
            } else {
                base_lo.clone()
            };
            let hi_c = hi.as_ref().map(|h| {
                let sort = format!("«c».{}", quote_ident(h));
                match end_text {
                    Some(text) => period_end_sql(&sort, &format!("«c».{}", quote_ident(text))),
                    None => sort,
                }
            });
            // A point value covers the span of the precision it was written in
            // (F-119), so it has a last instant, read from its lexical column.
            let point_last = match (hi, end_text) {
                (None, Some(text)) => {
                    // DATEADD by microseconds is not allowed on a DATE.
                    let sort = if lo_is_date {
                        format!("CAST({base_lo} AS DATETIME2(6))")
                    } else {
                        base_lo
                    };
                    Some(period_end_sql(&sort, &format!("«c».{}", quote_ident(text))))
                }
                _ => None,
            };
            date_pred(&lo_c, hi_c.as_deref(), point_last.as_deref(), value, binds)
        }
        TargetKind::Number { col } => {
            let (op, num) = num_prefix(value).map_err(|e| StoreError::Unsupported(e.into()))?;
            Ok(numeric_pred(
                &format!("CAST(«c».{} AS FLOAT)", quote_ident(col)),
                op,
                num,
                |v| format!("CAST({} AS FLOAT)", bind(binds, v)),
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
                &format!("CAST(«c».{} AS FLOAT)", quote_ident(vcol)),
                op,
                num,
                |v| format!("CAST({} AS FLOAT)", bind(binds, v)),
            );
            if let (Some(sys), Some(sc)) = (sys.filter(|s| !s.is_empty()), system) {
                let column = format!("«c».{}", quote_ident(sc));
                pred = format!("({pred} AND {})", exact(&column, &bind(binds, sys)));
            }
            if let (Some(u), Some(cc)) = (unit.filter(|s| !s.is_empty()), code) {
                let column = format!("«c».{}", quote_ident(cc));
                pred = format!("({pred} AND {})", exact(&column, &bind(binds, u)));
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
            let ty_c = format!("«c».{}", quote_ident(c_type));
            let id_c = format!("«c».{}", quote_ident(c_id));
            let url_c = format!("«c».{}", quote_ident(c_url));
            match classify_reference(modifier, value, types).map_err(StoreError::Unsupported)? {
                ReferenceMatch::Never => Ok("1 = 0".to_string()),
                ReferenceMatch::Url(url) => Ok(exact(&url_c, &bind(binds, url))),
                ReferenceMatch::Typed { ty, id } => {
                    let type_is = exact(&ty_c, &bind(binds, ty));
                    Ok(format!(
                        "({type_is} AND {})",
                        exact(&id_c, &bind(binds, id))
                    ))
                }
                ReferenceMatch::IdInTypes { id } => {
                    let ins: Vec<String> = types.iter().map(|t| bind(binds, t)).collect();
                    let id_is = exact(&id_c, &bind(binds, id));
                    Ok(format!("({ty_c} IN ({}) AND {id_is})", ins.join(", ")))
                }
                ReferenceMatch::BareId(id) => Ok(exact(&id_c, &bind(binds, id))),
            }
        }
        TargetKind::Uri { col } => {
            let _ = def;
            let column = format!("«c».{}", quote_ident(col));
            Ok(exact(&column, &bind(binds, value)))
        }
    }
}

/// FHIR date comparison against a derived sort column (plus an end column
/// for Periods, where equality means overlap).
///
/// For a Period, a missing start reads as -infinity and a missing end as
/// +infinity, but only when the other bound exists: a Period with neither is
/// an absent value and matches nothing, `ne` included.
fn date_pred(
    lo_col: &str,
    hi_col: Option<&str>,
    point_last: Option<&str>,
    value: &str,
    binds: &mut Vec<String>,
) -> Result<String, StoreError> {
    let (prefix, v) = date_prefix(value);
    let Some((lo_val, hi_val)) =
        fhir_store::search::date_bounds_utc(v, fhir_store::search::UtcFormat::IsoNoZ)
    else {
        return Err(StoreError::Unsupported("invalid date value".into()));
    };
    // "Starts before `b`" and "ends at or after `b`".
    let starts_before = |b: &str| match hi_col {
        Some(e) => format!("({lo_col} < {b} OR ({lo_col} IS NULL AND {e} IS NOT NULL))"),
        None => format!("{lo_col} < {b}"),
    };
    let ends_from =
        |e: &str, b: &str| format!("({e} >= {b} OR ({e} IS NULL AND {lo_col} IS NOT NULL))");
    Ok(match prefix {
        "eq" | "ne" => {
            let inner = match hi_col {
                // Period overlap: starts before the range ends, ends after
                // it begins.
                Some(e) => {
                    let hi_b = bind(binds, &hi_val);
                    let lo_b = bind(binds, &lo_val);
                    format!("({} AND {})", starts_before(&hi_b), ends_from(e, &lo_b))
                }
                None => {
                    let lo_b = bind(binds, &lo_val);
                    let hi_b = bind(binds, &hi_val);
                    match point_last {
                        // Contained: it starts in the range and nothing it
                        // covers reaches the end of the range.
                        Some(last) => format!(
                            "({lo_col} >= {lo_b} AND {lo_col} < {hi_b} AND ({last}) < {hi_b})"
                        ),
                        None => format!("({lo_col} >= {lo_b} AND {lo_col} < {hi_b})"),
                    }
                }
            };
            // An absent Period makes `inner` UNKNOWN (not false), so `NOT`
            // does not turn it into a match.
            if prefix == "eq" {
                inner
            } else {
                format!("NOT {inner}")
            }
        }
        "lt" => starts_before(&bind(binds, &lo_val)),
        "le" => starts_before(&bind(binds, &hi_val)),
        "eb" => {
            let lo_b = bind(binds, &lo_val);
            match (hi_col, point_last) {
                (None, Some(last)) => format!("({last}) < {lo_b}"),
                _ => format!("{} < {lo_b}", hi_col.unwrap_or(lo_col)),
            }
        }
        "sa" => {
            let hi_b = bind(binds, &hi_val);
            format!("{lo_col} >= {hi_b}")
        }
        "gt" | "ge" => {
            let b = bind(binds, if prefix == "gt" { &hi_val } else { &lo_val });
            match hi_col {
                Some(e) => ends_from(e, &b),
                None => match point_last {
                    Some(last) => format!("({last}) >= {b}"),
                    None => format!("{lo_col} >= {b}"),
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

#[cfg(test)]
mod escape_tests {
    use super::*;

    /// P6.2g: what is bound has its escapes resolved, and an escaped
    /// separator does not split.
    #[test]
    fn escaped_separators_are_bound_literally() {
        let map = fhir_mssql_map::model::RelMap::bundled("r5").expect("bundled map");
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

    /// F-157: point timestamp (`DATETIME2(6)`) columns keep their indexable
    /// column without a redundant `CAST`, and `DATE` columns are cast at most
    /// once (never `CAST(CAST(...) AS DATETIME2(6))`).
    #[test]
    fn point_date_cast_applies_only_to_date_columns_and_never_doubles() {
        let map = fhir_mssql_map::model::RelMap::bundled("r5").expect("bundled map");
        let patient = &map.resources["Patient"];

        // `Patient.death-date` / `deceasedDateTime` is a `Timestamptz` point column (`hi == None`).
        let death_q = build_search_sql(
            &map,
            patient,
            &[("death-date".into(), "2020-01-01T12:00:00Z".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("death-date query");
        assert!(
            !death_q.sql.contains("CAST("),
            "Timestamptz point column must not be wrapped in CAST: {}",
            death_q.sql
        );

        // `Patient.birthdate` is a `Date` point column with an `end_text` companion.
        let bday_q = build_search_sql(
            &map,
            patient,
            &[("birthdate".into(), "2020-01-01T12:00:00Z".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("birthdate query");
        assert!(
            bday_q.sql.contains("CAST("),
            "DATE column with time precision should cast: {}",
            bday_q.sql
        );
        assert!(
            !bday_q.sql.contains("CAST(CAST("),
            "DATE column must never be double-cast: {}",
            bday_q.sql
        );
    }
}

#[cfg(test)]
mod paging_tests {
    use super::*;

    /// P6.3c (F-171): a negative count or offset is refused, not compiled.
    #[test]
    fn a_negative_count_or_offset_is_refused() {
        let map = fhir_mssql_map::model::RelMap::bundled("r5").expect("bundled map");
        let rm = &map.resources["Patient"];
        for (count, offset) in [(-1, 0), (0, -1), (i64::MIN, 0)] {
            match build_search_sql(&map, rm, &[], count, offset, &[], None) {
                Err(StoreError::Unsupported(_)) => {}
                Err(other) => panic!("refused, but as {other:?}"),
                Ok(_) => panic!("count {count}, offset {offset} was compiled"),
            }
        }
        build_search_sql(&map, rm, &[], 0, 0, &[], None).expect("zero is a valid page");
        build_search_sql(&map, rm, &[], 10, 20, &[], None).expect("a positive page");
    }
}
