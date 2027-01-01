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
//! - **Numbers compare as `FLOAT`, never `DECIMAL`** (`M14.8`), by `TRY_CAST`:
//!   a stored number `FLOAT` cannot hold matches nothing (`M14.8a`). The column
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
//! - **Indexed adjuncts (`U1`–`U10`, `M14.16`, `P6.4a`).** `ColTy::Text` /
//!   `NVARCHAR(MAX)` columns cannot be indexed on SQL Server, so `TargetKind`
//!   equality routes through `[<col>_h]` (`BINARY(32)`, `U4a`) conjoined with
//!   `exact([<col>], @P)` (`U6`), and `TargetKind::Uri` (`:below`) narrows via
//!   `[<col>_idx]` (`NVARCHAR(450)`) conjoined with source confirmation (`U7`).

use fhir_mssql_map::fold::{digest, fold, prefix_upper};
use fhir_mssql_map::model::{Adjuncts, ColTy, RelMap, ResourceMap, SearchDef, TargetKind};
use fhir_store::search::{
    ReferenceMatch, classify_reference, cursor_comparison, date_prefix, like_escape, num_prefix,
    numeric_pred, split_or, split_or_escaped, split_pipes, unescape,
};

pub use fhir_store::search::SortKey;

use crate::StoreError;

/// A parameter value bound to a T-SQL statement (`Str` for text/date/number,
/// `Bytes` for `BINARY(32)` checksum adjuncts under `U4a`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bind {
    Str(String),
    Bytes(Vec<u8>),
}

impl Bind {
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            Self::Bytes(_) => None,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            Self::Str(_) => None,
        }
    }
}

pub struct CompiledQuery {
    pub sql: String,
    /// Same WHERE clause, counting instead of selecting (for _total).
    pub count_sql: String,
    /// How many leading binds `count_sql` uses (cursor/limit/offset binds
    /// belong only to the page query).
    pub count_binds: usize,
    pub binds: Vec<Bind>,
}

fn quote_ident(s: &str) -> String {
    format!("[{}]", s.replace(']', "]]"))
}

/// The most values one statement may bind (`M14.42`): 2,100 parameters, less the
/// two `sp_executesql` takes for itself.
const MAX_BINDS: usize = 2098;

/// Push a string value and return the `@Pn` placeholder for its position.
fn bind(binds: &mut Vec<Bind>, v: &str) -> String {
    binds.push(Bind::Str(v.to_string()));
    format!("@P{}", binds.len())
}

/// Push a 32-byte digest adjunct and return the `@Pn` placeholder (`U4a`).
fn bind_bytes(binds: &mut Vec<Bind>, v: [u8; 32]) -> String {
    binds.push(Bind::Bytes(v.to_vec()));
    format!("@P{}", binds.len())
}

fn adjunct_for<'a>(adjuncts: &'a [Adjuncts], col: &str) -> Option<&'a Adjuncts> {
    adjuncts.iter().find(|a| a.source == col)
}

fn row_filter_sql(
    alias: &str,
    filters: &[fhir_mssql_map::model::RowFilter],
    cols: &[fhir_mssql_map::model::Column],
    adjuncts: &[Adjuncts],
    binds: &mut Vec<Bind>,
) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|f| {
            let is_bool = cols
                .iter()
                .any(|c| c.name == f.col && matches!(c.ty, ColTy::Bool));
            if is_bool {
                let col = format!("{alias}.{}", quote_ident(&f.col));
                match f.value.as_str() {
                    "true" => format!("{col} = 1"),
                    "false" => format!("{col} = 0"),
                    _ => "1 = 0".to_string(),
                }
            } else {
                eq_text_col(alias, &f.col, adjuncts, &f.value, binds)
            }
        })
        .collect();
    Some(parts.join(" AND "))
}

/// Equality on a text column (`U4a`, `U6`, `P6.2c`): when the map materializes a
/// `BINARY(32)` digest adjunct, seek `[<col>_h]` first and confirm against
/// `[<col>]` with `exact` (`= AND DATALENGTH =`).
fn eq_text_col(
    alias: &str,
    col: &str,
    adjuncts: &[Adjuncts],
    val: &str,
    binds: &mut Vec<Bind>,
) -> String {
    let c = format!("{alias}.{}", quote_ident(col));
    if let Some(h) = adjunct_for(adjuncts, col).and_then(|a| a.digest.as_deref()) {
        let hp = bind_bytes(binds, digest(val));
        let vp = bind(binds, val);
        format!("({alias}.{} = {hp} AND {})", quote_ident(h), exact(&c, &vp))
    } else {
        let vp = bind(binds, val);
        exact(&c, &vp)
    }
}

fn in_text_col(
    alias: &str,
    col: &str,
    adjuncts: &[Adjuncts],
    vals: &[String],
    binds: &mut Vec<Bind>,
) -> String {
    if vals.is_empty() {
        return "1 = 0".to_string();
    }
    let c = format!("{alias}.{}", quote_ident(col));
    if let Some(h) = adjunct_for(adjuncts, col).and_then(|a| a.digest.as_deref()) {
        let hs: Vec<String> = vals.iter().map(|t| bind_bytes(binds, digest(t))).collect();
        let exs: Vec<String> = vals.iter().map(|t| exact(&c, &bind(binds, t))).collect();
        format!(
            "({alias}.{} IN ({}) AND ({}))",
            quote_ident(h),
            hs.join(", "),
            exs.join(" OR ")
        )
    } else {
        let ins: Vec<String> = vals.iter().map(|t| bind(binds, t)).collect();
        format!("{c} IN ({})", ins.join(", "))
    }
}

/// Width of the folded key columns, `NVARCHAR(450)` in `fhir-mssql-map::ddl`.
/// SQL Server counts UTF-16 units, so a character outside the Basic
/// Multilingual Plane takes two (`M14.16a`).
pub(crate) const KEY_UNITS: usize = 450;

/// The longest start of `s` that fits a folded key column, in whole characters.
pub(crate) fn fit_key(s: &str) -> &str {
    let mut units = 0usize;
    for (at, c) in s.char_indices() {
        units += c.len_utf16();
        if units > KEY_UNITS {
            return &s[..at];
        }
    }
    s
}

/// What a folded key column holds for `v`, and whether it leaves no room for
/// more: then every value that starts with `v` has this same key.
pub(crate) fn folded_key(v: &str) -> (String, bool) {
    let folded = fold(v);
    let key = fit_key(&folded);
    let full = key.len() < folded.len() || key.encode_utf16().count() == KEY_UNITS;
    (key.to_string(), full)
}

/// A folded search term, refused when the `_norm` column cannot hold it.
fn folded_term(value: &str) -> Result<String, StoreError> {
    let folded = fold(value);
    if fit_key(&folded).len() < folded.len() {
        return Err(StoreError::Unsupported(
            "folded string search term exceeds the 450-unit _norm bound; use :exact".to_string(),
        ));
    }
    Ok(folded)
}

fn bounded_prefix_pred(idx_c: &str, prefix: &str, binds: &mut Vec<Bind>) -> Option<String> {
    let (fb, full) = folded_key(prefix);
    if fb.is_empty() {
        return None;
    }
    Some(if full {
        format!("{idx_c} = {}", bind(binds, &fb))
    } else {
        let lo = bind(binds, &fb);
        match prefix_upper(&fb) {
            Some(hi) => format!("({idx_c} >= {lo} AND {idx_c} < {})", bind(binds, &hi)),
            None => format!("{idx_c} >= {lo}"),
        }
    })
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
        // Numbers are stored as their lexical text (`M3.6`), under which "10"
        // sorts before "9": order by the same cast filtering compares with.
        TargetKind::Number { col } | TargetKind::Quantity { value: col, .. } => {
            return Ok(format!("TRY_CAST(p.{} AS FLOAT)", quote_ident(col)));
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
    let mut binds: Vec<Bind> = Vec::new();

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
    // Unlike MySQL, this engine refuses an `ORDER BY` that names a column twice
    // (error 169). A repeated column cannot change the order, so it is skipped,
    // and the `id` tiebreaker is added only when no key already sorts by it.
    let mut sorted: Vec<String> = Vec::new();
    for key in sort {
        let col = sort_col(rm, key)?;
        if sorted.contains(&col) {
            continue;
        }
        // T-SQL's ISNULL is 2-argument; the CASE spells the same "nulls sort
        // after values under either direction" MySQL gets from 1-arg ISNULL.
        order.push(format!(
            "CASE WHEN {col} IS NULL THEN 1 ELSE 0 END, {col} {}",
            if key.descending { "DESC" } else { "ASC" }
        ));
        sorted.push(col);
    }
    if !sorted.iter().any(|c| c == "p.[id]") {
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
    binds: &mut Vec<Bind>,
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
            let ref_table = &rm.tables[fhir_mssql_map::model::index(t.table)];
            let (ref_alias, wrap) = if t.table == 0 {
                (alias.to_string(), None)
            } else {
                let tname = quote_ident(&ref_table.name);
                (
                    format!("c{d}"),
                    Some(format!(
                        "EXISTS (SELECT 1 FROM {schema}.{tname} c{d} \
                         WHERE c{d}.[rid] = {alias}.[id] AND "
                    )),
                )
            };
            let filter_sql = row_filter_sql(
                &ref_alias,
                &t.filter,
                &ref_table.cols,
                &ref_table.adjunct_cols,
                binds,
            );
            let ty_pred = eq_text_col(
                &ref_alias,
                c_type,
                &ref_table.adjunct_cols,
                target_type,
                binds,
            );
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let target_id = format!("{ref_alias}.{}", quote_ident(c_id));
            let joined = exact(&format!("{t_alias}.[id]"), &target_id);
            let prefix = match filter_sql {
                Some(f) => format!("{f} AND "),
                None => String::new(),
            };
            let core = format!(
                "({prefix}{ty_pred} AND EXISTS (SELECT 1 FROM \
                 {schema}.{tbase} {t_alias} WHERE {joined} AND {inner}))",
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
                let end_text = period_end_text(rm, t);
                let table = &rm.tables[fhir_mssql_map::model::index(t.table)];
                let cols = &table.cols;
                let adjuncts = &table.adjunct_cols;
                let pred = target_pred(def, t, end_text, cols, adjuncts, v, modifier, binds)?;
                let filter_sql = row_filter_sql("«c»", &t.filter, cols, adjuncts, binds);
                let combined = match filter_sql {
                    Some(f) => format!("({pred} AND {f})"),
                    None => pred,
                };
                let tname = quote_ident(&table.name);
                if t.table == 0 {
                    into.push(combined.replace("«c»", alias));
                } else {
                    let ca = format!("c{depth}x");
                    into.push(format!(
                    "EXISTS (SELECT 1 FROM {schema}.{tname} {ca} WHERE {ca}.[rid] = {alias}.[id] AND {})",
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

/// The lexical column behind a Period target's end sort column: the one that
/// still says how precise the stated end was. The generator adds both under
/// the same element path.
fn period_end_text<'a>(
    rm: &'a ResourceMap,
    t: &fhir_mssql_map::model::SearchTarget,
) -> Option<&'a str> {
    // A Period's end, or the value itself for a point date (F-119).
    let (TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi }) = &t.kind else {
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
#[allow(clippy::too_many_arguments)]
fn target_pred(
    _def: &SearchDef,
    t: &fhir_mssql_map::model::SearchTarget,
    end_text: Option<&str>,
    cols: &[fhir_mssql_map::model::Column],
    adjuncts: &[Adjuncts],
    value: &str,
    modifier: Option<&str>,
    binds: &mut Vec<Bind>,
) -> Result<String, StoreError> {
    // P6.2g: `raw` for splitting at `|`, `value` with its escapes resolved.
    let raw = value;
    let unescaped = unescape(raw);
    let value = unescaped.as_str();
    // Only string, reference, and uri targets give a modifier a meaning here.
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
            let c = format!("«c».{}", quote_ident(col));
            let Some(n) = norm else {
                return match modifier {
                    Some("exact") => Ok(eq_text_col("«c»", col, adjuncts, value, binds)),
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
            match modifier {
                Some("exact") => Ok(eq_text_col("«c»", col, adjuncts, value, binds)),
                Some("contains") => {
                    let folded = folded_term(value)?;
                    Ok(format!(
                        "{nc} LIKE {} ESCAPE '\\'",
                        bind(binds, &format!("%{}%", like_literal(&folded)))
                    ))
                }
                None | Some("text") => {
                    let folded = folded_term(value)?;
                    let lo = bind(binds, &folded);
                    let range = match prefix_upper(&folded) {
                        Some(hi) => format!("({nc} >= {lo} AND {nc} < {})", bind(binds, &hi)),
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
            // Any other text matches nothing: SQL Server would fail to convert
            // it, or read `1` and `0` as booleans, which FHIR does not.
            let is_bit = cols
                .iter()
                .any(|c| c.name == *code && c.ty == fhir_mssql_map::model::ColTy::Bool);
            let code_is = |v: &str, binds: &mut Vec<Bind>| {
                if is_bit {
                    match v {
                        "true" => format!("{code_c} = 1"),
                        "false" => format!("{code_c} = 0"),
                        _ => "1 = 0".to_string(),
                    }
                } else {
                    eq_text_col("«c»", code, adjuncts, v, binds)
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
                        Ok(eq_text_col("«c»", sys_col, adjuncts, sys, binds))
                    } else {
                        let system_is = eq_text_col("«c»", sys_col, adjuncts, sys, binds);
                        Ok(format!("({system_is} AND {})", code_is(cv, binds)))
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi } => {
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
                &format!("TRY_CAST(«c».{} AS FLOAT)", quote_ident(col)),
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
                &format!("TRY_CAST(«c».{} AS FLOAT)", quote_ident(vcol)),
                op,
                num,
                |v| format!("CAST({} AS FLOAT)", bind(binds, v)),
            );
            if let (Some(sys), Some(sc)) = (sys.filter(|s| !s.is_empty()), system) {
                pred = format!(
                    "({pred} AND {})",
                    eq_text_col("«c»", sc, adjuncts, sys, binds)
                );
            }
            if let (Some(u), Some(cc)) = (unit.filter(|s| !s.is_empty()), code) {
                pred = format!(
                    "({pred} AND {})",
                    eq_text_col("«c»", cc, adjuncts, u, binds)
                );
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
        } => match classify_reference(modifier, value, types).map_err(StoreError::Unsupported)? {
            ReferenceMatch::Never => Ok("1 = 0".to_string()),
            ReferenceMatch::Url(url) => Ok(eq_text_col("«c»", c_url, adjuncts, url, binds)),
            ReferenceMatch::Typed { ty, id } => {
                let type_is = eq_text_col("«c»", c_type, adjuncts, ty, binds);
                Ok(format!(
                    "({type_is} AND {})",
                    eq_text_col("«c»", c_id, adjuncts, id, binds)
                ))
            }
            ReferenceMatch::IdInTypes { id } => {
                let type_in = in_text_col("«c»", c_type, adjuncts, types, binds);
                let id_is = eq_text_col("«c»", c_id, adjuncts, id, binds);
                Ok(format!("({type_in} AND {id_is})"))
            }
            ReferenceMatch::BareId(id) => Ok(eq_text_col("«c»", c_id, adjuncts, id, binds)),
        },
        TargetKind::Uri { col } => {
            let column = format!("«c».{}", quote_ident(col));
            let adj = adjunct_for(adjuncts, col);
            match modifier {
                None => {
                    let mut parts = Vec::new();
                    if let Some(idx) = adj.and_then(|a| a.bounded.as_deref()) {
                        let (fb, _) = folded_key(value);
                        if !fb.is_empty() {
                            parts.push(format!("«c».{} = {}", quote_ident(idx), bind(binds, &fb)));
                        }
                    }
                    parts.push(eq_text_col("«c»", col, adjuncts, value, binds));
                    if parts.len() == 1 {
                        Ok(parts.remove(0))
                    } else {
                        Ok(format!("({})", parts.join(" AND ")))
                    }
                }
                Some("below") => {
                    if value.is_empty() {
                        return Err(StoreError::Unsupported(
                            ":below requires a non-empty URI".to_string(),
                        ));
                    }
                    let idx_col = adj.and_then(|a| a.bounded.as_deref());
                    if value.ends_with('/') {
                        let filter = idx_col.and_then(|idx| {
                            bounded_prefix_pred(&format!("«c».{}", quote_ident(idx)), value, binds)
                        });
                        let confirm = format!(
                            "{column} LIKE {} ESCAPE '\\'",
                            bind(binds, &format!("{}%", like_literal(value)))
                        );
                        Ok(match filter {
                            Some(f) => format!("({f} AND {confirm})"),
                            None => confirm,
                        })
                    } else {
                        let slash = format!("{value}/");
                        let filter = idx_col.and_then(|idx| {
                            let idx_c = format!("«c».{}", quote_ident(idx));
                            let (fb, full) = folded_key(value);
                            if fb.is_empty() {
                                None
                            } else if full {
                                Some(format!("{idx_c} = {}", bind(binds, &fb)))
                            } else {
                                let eq_f = format!("{idx_c} = {}", bind(binds, &fb));
                                bounded_prefix_pred(&idx_c, &slash, binds)
                                    .map(|p| format!("({eq_f} OR {p})"))
                            }
                        });
                        let confirm_eq = exact(&column, &bind(binds, value));
                        let confirm_pfx = format!(
                            "{column} LIKE {} ESCAPE '\\'",
                            bind(binds, &format!("{}%", like_literal(&slash)))
                        );
                        let confirm = format!("({confirm_eq} OR {confirm_pfx})");
                        Ok(match filter {
                            Some(f) => format!("({f} AND {confirm})"),
                            None => confirm,
                        })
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
            &format!("«c».[{low}]"),
            &format!("«c».[{high}]"),
            |upper, v| {
                let (value, system, code) = if upper {
                    (high, high_system, high_code)
                } else {
                    (low, low_system, low_code)
                };
                let bound = fhir_mssql_map::model::SearchTarget {
                    table: t.table,
                    kind: TargetKind::Quantity {
                        value: value.clone(),
                        system: system.clone(),
                        code: code.clone(),
                    },
                    filter: Vec::new(),
                };
                target_pred(_def, &bound, None, cols, adjuncts, v, None, binds)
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
            let bc = format!("«c».{}", quote_ident(bool_col));
            match token_code {
                Some("true") => {
                    let mut disj = vec![format!("{bc} = 1")];
                    for p in present_cols {
                        disj.push(format!("«c».{} IS NOT NULL", quote_ident(p)));
                    }
                    Ok(format!("({})", disj.join(" OR ")))
                }
                Some("false") => {
                    let mut conj = vec![format!("({bc} IS NULL OR {bc} = 0)")];
                    for p in present_cols {
                        conj.push(format!("«c».{} IS NULL", quote_ident(p)));
                    }
                    Ok(format!("({})", conj.join(" AND ")))
                }
                _ => Ok("1 = 0".to_string()),
            }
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
    binds: &mut Vec<Bind>,
) -> Result<String, StoreError> {
    let (prefix, v) = date_prefix(value);
    let Some((lo_val, hi_val)) =
        fhir_store::search::date_range_utc(v, fhir_store::search::UtcFormat::IsoNoZ)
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
    let hi_val = match hi_val {
        Some(hi) => hi,
        // The range runs to the end of 9999, which no bound can follow (F-211).
        None => {
            let from_lo = || match hi_col {
                Some(e) => ends_from(e, &bind(binds, &lo_val)),
                None => format!("{lo_col} >= {}", bind(binds, &lo_val)),
            };
            if let Some(sql) =
                fhir_store::search::endless_range_pred(prefix, lo_col, hi_col, from_lo)
            {
                return Ok(sql);
            }
            // `lt`, `ge` and `eb` compare with the start only.
            String::new()
        }
    };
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
        let end = Some("e");
        let mut binds = Vec::new();
        let sql = date_pred("s", end, None, "gt9999-12-31", &mut binds).expect("compiles");
        assert_eq!(sql, "(e IS NULL AND s IS NOT NULL)");
        // The day before is an ordinary range.
        assert_eq!(point("9999-12-30").1, 2);
    }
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

    /// Without the column that holds a date's text, or a quantity's code, dates
    /// compare by their stored start, and a code matches nothing (P6.2f).
    #[test]
    fn a_search_compiles_without_the_companion_columns() {
        use fhir_mssql_map::model::{RelMap, TargetKind};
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
                                q.sql.contains(&format!("{}{n}", "@P")),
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
        let map = fhir_mssql_map::model::RelMap::bundled("r5").expect("bundled map");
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
