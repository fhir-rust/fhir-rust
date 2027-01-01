//! Search-query construction for Oracle (spec section 14, `T11.2`).
//!
//! # Live-verified, 2026-08-04 (**F-68**)
//!
//! Written 2026-08-04 with no Oracle Instant Client available in the build
//! environment (`fhir-oracle/spec/14-oracle-dialect.md` `M14.23`), and for a
//! time unverified beyond a clean compile (**F-66**). Instant Client is now
//! installed and `tests/oracle_store.rs::search_by_token_and_family_name`
//! exercises this file live against `gvenzl/oracle-free:23-slim-faststart` —
//! a fold-insensitive `family` search (the `TargetKind::Str` path) and a
//! `token` search on a boolean column (`Patient.active`).
//!
//! That second case is where this file's one live-found defect was: binding
//! the string `"true"` against `active`'s `NUMBER(1)` column raised
//! `ORA-01722: unable to convert string value containing 't' to a number` —
//! Oracle, unlike SQL Server/MySQL, does not implicitly convert `'true'`/
//! `'false'` to a number. Fixed with a `Bind::I64` variant and a
//! `col_is_bool` lookup so `target_pred`'s `Token` branch binds `0`/`1`
//! instead of text whenever the target column is `ColTy::Bool`.
//!
//! **Source confirmation (`U6`):** every equality predicate against a digest
//! adjunct (`<col>_h`) also confirms the value against the source column
//! (`confirm_source_eq` via `DBMS_LOB.COMPARE` for `CLOB`s, splitting strings
//! above 3,000 UTF-8 bytes across `TO_CLOB(:n)` chunks to avoid `ORA-01461`,
//! and checking `IS NULL OR DBMS_LOB.GETLENGTH = 0` for empty strings).
//! Live-verified against Oracle Free 23 in `tests/main/search.rs`, including
//! simulated digest collisions (`digest_adjunct_collision_is_rejected_by_source_clob_confirmation`).
//!
//! Forked from the MySQL/SQL Server builders rather than shared with them:
//! the ports are independent by design (M14.0a). What is genuinely different
//! here, per the annex:
//!
//! - **Placeholders are positional `:1, :2, …`** (`M14.21`). The `oracle`
//!   crate's `Connection::execute`/`query` bind `&[&dyn ToSql]` in order, so
//!   the placeholder is generated from the bind vector's length at the
//!   moment each value is pushed, exactly as `mssql_search.rs`'s `bind()`
//!   does for `@Pn`.
//! - **Identifiers are double-quoted**, matching `ddl.rs`.
//! - **A `CLOB` (`ColTy::Text`, `ColTy::Jsonb`) answers no comparison at
//!   all** — `ORA-22848` on `=`, `ORA-02327` on an index — measured live
//!   against 26ai while writing `ddl.rs` (`M14.9`, `M14.23b`). Unlike SQL
//!   Server's `NVARCHAR(MAX)`, which at least answers `=` and merely can't be
//!   indexed, a search against a raw `CLOB` column **cannot be expressed** on
//!   this engine. Every comparison against a `Text`/`Jsonb`-typed target in
//!   this builder therefore goes through the `U1`–`U10` adjunct pair
//!   (`<col>_idx` for prefix/range, `<col>_h` for equality) rather than the
//!   source column — the opposite choice from `mssql_search.rs`, which
//!   deliberately leaves `Text` columns unindexed-but-searchable because SQL
//!   Server allows that shortcut and Oracle does not.
//! - **Equality against the digest adjunct is a client-computed SHA-256**
//!   (`fold::digest`, `U4a`), compared as `RAW(32)`. This is the write-side
//!   function applied to the search term, so it only works when the digest
//!   was written the same way — which it was, per `M14.26`, if the map this
//!   query runs against is the one that shredded the data.
//! - **`U6` confirming comparison.** Every `<col>_h` digest hit is confirmed
//!   against the source `CLOB` with `DBMS_LOB.COMPARE` (or `=` on bounded
//!   columns), so a 256-bit digest collision cannot leak another patient's
//!   record (`U8`).
//! - **Numbers compare via `TO_NUMBER`, not a fixed-scale cast.** Oracle's
//!   bare `NUMBER` has no declared scale to round to (`M14.7`). A stored
//!   number `NUMBER` cannot hold matches nothing (`M14.7a`).
//! - **Dates parse with an explicit format model**, `TO_TIMESTAMP(:n,
//!   'YYYY-MM-DD"T"HH24:MI:SS.FF6')`, so the comparison does not depend on
//!   `NLS_TIMESTAMP_FORMAT` matching the fixed-width UTC text this store
//!   writes.
//! - **No boolean literal.** Oracle has no bare `TRUE`/`FALSE` usable in a
//!   `WHERE` clause at the `M14.2` floor (12.2); an always-false predicate is
//!   `1 = 0`.
//! - **Paging is `OFFSET … ROWS FETCH NEXT … ROWS ONLY`**, available from 12c
//!   (`M14.21`) — same syntax as SQL Server, unlike MySQL's `LIMIT`.

use fhir_oracle_map::fold::{bounded, digest, fold, prefix_upper};
use fhir_oracle_map::model::{
    Adjuncts, Elem, ElemKind, RelMap, ResourceMap, SearchDef, TargetKind,
};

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
    pub binds: Vec<Bind>,
}

/// A bind value, owned. Oracle's `ToSql` needs concrete types, and this
/// builder mixes strings, raw digest bytes, and integers in one parameter
/// list.
///
/// `I64` exists because `Str` alone was wrong, found live: a token search on
/// `Patient.active` (`ColTy::Bool`, `NUMBER(1)`) bound the URL query value
/// `"true"` as a plain string, and Oracle's implicit conversion refused it —
/// `ORA-01722: unable to convert string value containing 't' to a number`.
/// Unlike SQL Server/MySQL, Oracle does not accept `'true'`/`'false'` where a
/// number is expected.
#[derive(Debug, Clone)]
pub enum Bind {
    Str(String),
    Bytes(Vec<u8>),
    I64(i64),
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Push a value and return the `:n` placeholder for its position.
fn bind_str(binds: &mut Vec<Bind>, v: &str) -> String {
    binds.push(Bind::Str(v.to_string()));
    format!(":{}", binds.len())
}

fn bind_bytes(binds: &mut Vec<Bind>, v: [u8; 32]) -> String {
    binds.push(Bind::Bytes(v.to_vec()));
    format!(":{}", binds.len())
}

fn bind_i64(binds: &mut Vec<Bind>, v: i64) -> String {
    binds.push(Bind::I64(v));
    format!(":{}", binds.len())
}

/// FHIR token search binds `true`/`false` for a boolean code column
/// (`ColTy::Bool`, `NUMBER(1)`). Anything else is not a valid FHIR boolean
/// token and returns `None` so the caller emits `1 = 0` rather than matching
/// `0` (`false`) rows.
fn bool_token_as_i64(v: &str) -> Option<i64> {
    match v {
        "true" => Some(1),
        "false" => Some(0),
        _ => None,
    }
}

/// A stored decimal as a number, NULL when `NUMBER` cannot hold it, so that one
/// such value does not fail every search that reads it (`M14.7a`).
fn stored_number(col: &str) -> String {
    format!("TO_NUMBER({col} DEFAULT NULL ON CONVERSION ERROR)")
}

/// [`stored_number`] as a sort key. `ORDER BY` puts a number that overflowed
/// before or after every other, although the same expression `IS NULL`; only
/// inside the range `NUMBER` holds is it sorted by value (`M14.7a`).
fn sortable_number(col: &str) -> String {
    const MAX: &str = "9.9999999999999999999999999999999999999E125";
    let n = stored_number(col);
    format!("CASE WHEN {n} BETWEEN -{MAX} AND {MAX} THEN {n} END")
}

/// The comparison and the number of a search term (`P6.2`), refused when
/// `NUMBER` cannot hold it: `lt` such a number would otherwise find nothing.
fn number_term(value: &str) -> Result<(&'static str, &str), StoreError> {
    let (op, num) = num_prefix(value).map_err(|e| StoreError::Unsupported(e.into()))?;
    if num.parse::<f64>().is_ok_and(|n| n.abs() < 1e126) {
        Ok((op, num))
    } else {
        Err(StoreError::Unsupported(
            "number out of range: this engine holds less than 1e126".into(),
        ))
    }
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
    let cols = &rm.base_table().cols;
    // A CLOB cannot be an ORDER BY key (`ORA-22848`): refuse by name rather
    // than let the database fail the statement (`A7.11`).
    if col_is_clob(cols, col) {
        return Err(StoreError::Unsupported(format!(
            "cannot sort by {:?}: not supported on this engine",
            key.code
        )));
    }
    // A decimal is stored as its text (`M14.7`); ordering the text would put
    // 10 before 9.
    let is_text_number = cols
        .iter()
        .any(|c| &c.name == col && matches!(c.ty, fhir_oracle_map::model::ColTy::Numeric));
    Ok(if is_text_number {
        sortable_number(&format!("p.{}", quote_ident(col)))
    } else {
        format!("p.{}", quote_ident(col))
    })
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
    let schema = quote_ident(&map.schema);
    let base = quote_ident(&rm.base_table().name);
    let from = format!("FROM {schema}.{base} p");
    let mut sql = format!("SELECT p.\"id\" {from}");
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
                .map(|v| format!("p.\"id\" = {}", bind_str(&mut binds, v)))
                .collect();
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        if name == "_lastUpdated" {
            let mut ors = Vec::new();
            for v in split_or(value) {
                ors.push(date_pred("p.\"last_updated\"", None, None, &v, &mut binds)?);
            }
            wheres.push(format!("({})", ors.join(" OR ")));
            continue;
        }
        wheres.push(param_predicate(
            map, rm, "p", rawname, value, &mut binds, 0,
        )?);
    }
    let mut where_clause = String::new();
    if !wheres.is_empty() {
        where_clause = format!(" WHERE {}", wheres.join(" AND "));
    }
    let count_sql = format!("SELECT COUNT(*) {from}{where_clause}");
    let count_binds = binds.len();
    if let Some(after) = after_id {
        let op = cursor_comparison(sort).map_err(StoreError::Unsupported)?;
        let pred = format!("p.\"id\" {op} {}", bind_str(&mut binds, after));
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
    if !sort.iter().any(|k| k.code == "_id") {
        order.push("p.\"id\" ASC".to_string());
    }
    sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    sql.push_str(&format!(
        " OFFSET {offset} ROWS FETCH NEXT {count} ROWS ONLY"
    ));
    // P6.3b: past this the engine fails with an error that reads as a database
    // fault. The count query's binds are a prefix of these.
    if binds.len() > MAX_BINDS {
        return Err(StoreError::Unsupported(format!(
            "search needs {} bound values; Oracle takes at most {MAX_BINDS}: \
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
            let ref_table = &rm.tables[fhir_oracle_map::model::index(t.table)];
            let d = depth;
            let (ref_alias, wrap) = if t.table == 0 {
                (alias.to_string(), None)
            } else {
                let tname = quote_ident(&ref_table.name);
                (
                    format!("c{d}"),
                    Some(format!(
                        "EXISTS (SELECT 1 FROM {schema}.{tname} c{d} \
                         WHERE c{d}.\"rid\" = {alias}.\"id\" AND "
                    )),
                )
            };
            let filter_sql = row_filter_sql(
                &ref_alias,
                &t.filter,
                &ref_table.adjunct_cols,
                &ref_table.cols,
                binds,
            );
            let ty_pred = eq_text_col(
                &ref_alias,
                c_type,
                &ref_table.adjunct_cols,
                &ref_table.cols,
                target_type,
                binds,
            );
            let id_expr = if col_is_clob(&ref_table.cols, c_id) {
                format!("DBMS_LOB.SUBSTR({ref_alias}.{}, 64, 1)", quote_ident(c_id))
            } else {
                format!("{ref_alias}.{}", quote_ident(c_id))
            };
            let t_alias = format!("t{d}");
            let inner = param_predicate(map, target_rm, &t_alias, rest, value, binds, depth + 1)?;
            let prefix = match filter_sql {
                Some(f) => format!("{f} AND "),
                None => String::new(),
            };
            let core = format!(
                "({prefix}{ty_pred} AND EXISTS (SELECT 1 FROM \
                 {schema}.{tbase} {t_alias} WHERE {t_alias}.\"id\" = \
                 {id_expr} AND {inner}))",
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
                let adjuncts = rm.tables[fhir_oracle_map::model::index(t.table)]
                    .adjunct_cols
                    .clone();
                let cols = &rm.tables[fhir_oracle_map::model::index(t.table)].cols;
                let end_text = period_end_text(rm, t);
                let pred = target_pred(def, t, v, modifier, &adjuncts, cols, end_text, binds)?;
                let filter_sql = row_filter_sql("«c»", &t.filter, &adjuncts, cols, binds);
                let combined = match filter_sql {
                    Some(f) => format!("({pred} AND {f})"),
                    None => pred,
                };
                let tname = quote_ident(&rm.tables[fhir_oracle_map::model::index(t.table)].name);
                if t.table == 0 {
                    into.push(combined.replace("«c»", alias));
                } else {
                    let ca = format!("c{depth}x");
                    into.push(format!(
                    "EXISTS (SELECT 1 FROM {schema}.{tname} {ca} WHERE {ca}.\"rid\" = {alias}.\"id\" AND {})",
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

/// The adjunct pair for one column, if the map generated one — `None` when
/// the column is not `Text`/`Jsonb` (indexable directly) or when this table
/// simply has no adjunct for it (which `U9`/`U11` should prevent for any
/// column an actual search reaches).
fn adjunct_for<'a>(adjuncts: &'a [Adjuncts], col: &str) -> Option<&'a Adjuncts> {
    adjuncts.iter().find(|a| a.source == col)
}

/// Is this column declared `ColTy::Bool` (`NUMBER(1)`)? Needed only for
/// `Token`, where a bare boolean code (`Patient.active`) binds as `0`/`1`,
/// never as the string `"true"`/`"false"` Oracle refuses (see `Bind::I64`'s
/// doc comment).
fn col_is_bool(cols: &[fhir_oracle_map::model::Column], name: &str) -> bool {
    cols.iter()
        .any(|c| c.name == name && matches!(c.ty, fhir_oracle_map::model::ColTy::Bool))
}

fn col_is_clob(cols: &[fhir_oracle_map::model::Column], name: &str) -> bool {
    cols.iter().any(|c| {
        c.name == name
            && matches!(
                c.ty,
                fhir_oracle_map::model::ColTy::Text | fhir_oracle_map::model::ColTy::Jsonb
            )
    })
}

/// Confirm a digest-adjunct match against the source column (`U6`, `U8`).
///
/// For `CLOB` columns (`ColTy::Text`, `ColTy::Jsonb`), Oracle forbids `=`
/// (`ORA-22848`) and rejects bound `VARCHAR2` values past 4,000 bytes
/// (`ORA-01461`), so non-empty strings are chunked on UTF-8 boundaries
/// (`<= 3000` bytes per `TO_CLOB(:n)` bind) and compared with
/// `DBMS_LOB.COMPARE`. Empty strings normalize to `NULL` in Oracle, so `""`
/// checks `IS NULL OR DBMS_LOB.GETLENGTH = 0`.
fn clob_chunks_expr(val: &str, binds: &mut Vec<Bind>) -> String {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < val.len() {
        let mut end = (start + 3000).min(val.len());
        while !val.is_char_boundary(end) {
            end -= 1;
        }
        chunks.push(format!("TO_CLOB({})", bind_str(binds, &val[start..end])));
        start = end;
    }
    chunks.join(" || ")
}

fn confirm_source_eq(
    alias: &str,
    col: &str,
    cols: &[fhir_oracle_map::model::Column],
    val: &str,
    binds: &mut Vec<Bind>,
) -> String {
    if !col_is_clob(cols, col) {
        return format!("{alias}.{} = {}", quote_ident(col), bind_str(binds, val));
    }
    let col_q = format!("{alias}.{}", quote_ident(col));
    if val.is_empty() {
        return format!("({col_q} IS NULL OR DBMS_LOB.GETLENGTH({col_q}) = 0)");
    }
    format!(
        "DBMS_LOB.COMPARE({col_q}, {}) = 0",
        clob_chunks_expr(val, binds)
    )
}

/// Confirm a bounded-adjunct prefix match against the source column (`U7`, `U8`).
///
/// `DBMS_LOB.GETLENGTH` and `DBMS_LOB.COMPARE`'s `amount` argument both count
/// UTF-16 code units on an `AL32UTF8` `CLOB` (stored as `AL16UTF16`), so we
/// compute `prefix.encode_utf16().count()` rather than Rust char or UTF-8 byte
/// counts, and push the positional binds in strict left-to-right SQL order.
fn confirm_source_prefix(
    alias: &str,
    col: &str,
    cols: &[fhir_oracle_map::model::Column],
    prefix: &str,
    binds: &mut Vec<Bind>,
) -> String {
    if !col_is_clob(cols, col) {
        let c = format!("{alias}.{}", quote_ident(col));
        let lo = bind_str(binds, prefix);
        return match prefix_upper(prefix) {
            Some(hi) => format!("({c} >= {lo} AND {c} < {})", bind_str(binds, &hi)),
            None => format!("{c} >= {lo}"),
        };
    }
    let col_q = format!("{alias}.{}", quote_ident(col));
    let n_units = i64::try_from(prefix.encode_utf16().count()).unwrap_or(i64::MAX);
    let len_lo = bind_i64(binds, n_units);
    let expr = clob_chunks_expr(prefix, binds);
    let len_cmp = bind_i64(binds, n_units);
    format!(
        "CASE WHEN DBMS_LOB.GETLENGTH({col_q}) >= {len_lo} \
         THEN DBMS_LOB.COMPARE({col_q}, {expr}, {len_cmp}, 1, 1) ELSE 1 END = 0"
    )
}

/// Range/equality predicate against an indexed 450-character `<col>_idx` column (`U5`/`U7`).
fn bounded_prefix_pred(idx_c: &str, prefix: &str, binds: &mut Vec<Bind>) -> Option<String> {
    let fb = bounded(prefix, 450);
    if fb.is_empty() {
        return None;
    }
    Some(if fb.chars().count() >= 450 {
        format!("{idx_c} = {}", bind_str(binds, &fb))
    } else {
        let lo = bind_str(binds, &fb);
        match prefix_upper(&fb) {
            Some(hi) => format!("({idx_c} >= {lo} AND {idx_c} < {})", bind_str(binds, &hi)),
            None => format!("{idx_c} >= {lo}"),
        }
    })
}

fn row_filter_sql(
    alias: &str,
    filters: &[fhir_oracle_map::model::RowFilter],
    adjuncts: &[Adjuncts],
    cols: &[fhir_oracle_map::model::Column],
    binds: &mut Vec<Bind>,
) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|f| {
            if col_is_bool(cols, &f.col) {
                match bool_token_as_i64(&f.value) {
                    Some(b) => format!("{alias}.{} = {}", quote_ident(&f.col), bind_i64(binds, b)),
                    None => "1 = 0".to_string(),
                }
            } else {
                eq_text_col(alias, &f.col, adjuncts, cols, &f.value, binds)
            }
        })
        .collect();
    Some(parts.join(" AND "))
}

/// Compare a text column for equality on Oracle without raising `ORA-00932`:
/// prefer the `RAW(32)` digest adjunct (`U2a`/`F-50`) conjoined with
/// [`confirm_source_eq`] (`U6`), fall back to `DBMS_LOB.COMPARE` when the
/// column is an unindexed `CLOB`, or compare directly when bounded.
fn eq_text_col(
    alias: &str,
    col: &str,
    adjuncts: &[Adjuncts],
    cols: &[fhir_oracle_map::model::Column],
    val: &str,
    binds: &mut Vec<Bind>,
) -> String {
    if let Some(h) = adjunct_for(adjuncts, col).and_then(|a| a.digest.as_deref()) {
        format!(
            "({alias}.{} = {} AND {})",
            quote_ident(h),
            bind_bytes(binds, digest(val)),
            confirm_source_eq(alias, col, cols, val, binds)
        )
    } else if col_is_clob(cols, col) {
        confirm_source_eq(alias, col, cols, val, binds)
    } else {
        format!("{alias}.{} = {}", quote_ident(col), bind_str(binds, val))
    }
}

/// Compare a text column against a set of values without raising `ORA-00932`.
fn in_text_col(
    alias: &str,
    col: &str,
    adjuncts: &[Adjuncts],
    cols: &[fhir_oracle_map::model::Column],
    vals: &[String],
    binds: &mut Vec<Bind>,
) -> String {
    if vals.is_empty() {
        return "1 = 0".to_string();
    }
    if let Some(h) = adjunct_for(adjuncts, col).and_then(|a| a.digest.as_deref()) {
        let ins: Vec<String> = vals.iter().map(|v| bind_bytes(binds, digest(v))).collect();
        let confirms: Vec<String> = vals
            .iter()
            .map(|v| confirm_source_eq(alias, col, cols, v, binds))
            .collect();
        format!(
            "({alias}.{} IN ({}) AND ({}))",
            quote_ident(h),
            ins.join(", "),
            confirms.join(" OR ")
        )
    } else if col_is_clob(cols, col) {
        let ors: Vec<String> = vals
            .iter()
            .map(|v| confirm_source_eq(alias, col, cols, v, binds))
            .collect();
        format!("({})", ors.join(" OR "))
    } else {
        let ins: Vec<String> = vals.iter().map(|v| bind_str(binds, v)).collect();
        format!("{alias}.{} IN ({})", quote_ident(col), ins.join(", "))
    }
}

/// For a Period target, the column holding the end as written, from which its
/// precision is read (`period_end_instant`).
fn period_end_text<'a>(
    rm: &'a ResourceMap,
    t: &fhir_oracle_map::model::SearchTarget,
) -> Option<&'a str> {
    // A Period's end, or the value itself for a point date (F-119).
    let (TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi }) = &t.kind else {
        return None;
    };
    let hi = hi.as_ref().unwrap_or(lo);
    // Walk the element tree tracking which table each element lands in:
    // column names are unique only within a table.
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![(rm.root, 0u32)];
    while let Some((node, table)) = todo.pop() {
        if !seen.insert((node, table)) {
            continue;
        }
        let mut elems: Vec<(&Elem, u32)> = rm.nodes[fhir_oracle_map::model::index(node)]
            .elems
            .iter()
            .map(|e| (e, table))
            .collect();
        while let Some((e, parent)) = elems.pop() {
            let table = e.table.unwrap_or(parent);
            match &e.kind {
                ElemKind::Prim(pc) if table == t.table && pc.sort.as_ref() == Some(hi) => {
                    return Some(&pc.col);
                }
                ElemKind::Group(n) => todo.push((*n, table)),
                ElemKind::Choice(variants) => elems.extend(variants.iter().map(|v| (v, table))),
                _ => {}
            }
        }
    }
    None
}

/// The last instant a Period end covers. The sort column holds the *first*
/// instant of what was written, so `2018-02` would otherwise end on the 1st.
/// `text` is the end as written: 4, 7 or 10 characters is a year, month or
/// day. `LAST_DAY` rather than "next period minus one tick", which would
/// overflow for the year 9999.
fn period_end_instant(sort: &str, text: &str) -> String {
    let rest_of_day = "INTERVAL '0 23:59:59.999999' DAY TO SECOND(6)";
    format!(
        "CASE LENGTH({text}) \
         WHEN 4 THEN CAST(LAST_DAY(ADD_MONTHS({sort}, 11)) AS TIMESTAMP) + {rest_of_day} \
         WHEN 7 THEN CAST(LAST_DAY({sort}) AS TIMESTAMP) + {rest_of_day} \
         WHEN 10 THEN {sort} + {rest_of_day} \
         ELSE {sort} END"
    )
}

/// One predicate for one target and one value. Column references use the
/// placeholder «c» for the table alias.
#[allow(clippy::too_many_arguments)]
fn target_pred(
    def: &SearchDef,
    t: &fhir_oracle_map::model::SearchTarget,
    value: &str,
    modifier: Option<&str>,
    adjuncts: &[Adjuncts],
    cols: &[fhir_oracle_map::model::Column],
    end_text: Option<&str>,
    binds: &mut Vec<Bind>,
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
            TargetKind::Str { .. } | TargetKind::Reference { .. } | TargetKind::Uri { .. }
        )
    {
        return Err(StoreError::Unsupported(format!(
            "unsupported modifier :{m}"
        )));
    }
    match &t.kind {
        TargetKind::Str { col, norm } => {
            // `norm` (the folded companion) is always `ColTy::TextC` —
            // bounded and indexable — regardless of dialect (shared `gen`),
            // so the fold-insensitive path below never touches the raw
            // (possibly `CLOB`) column at all. Only `:exact` and the no-`norm`
            // fallback do, and both go through the digest adjunct on this
            // engine rather than `=` against `col` directly (`M14.9`).
            let Some(n) = norm else {
                let adj = adjunct_for(adjuncts, col);
                return match modifier {
                    Some("exact") | None | Some("text") => {
                        let Some(h) = adj.and_then(|a| a.digest.as_deref()) else {
                            return Err(StoreError::Unsupported(format!(
                                "search parameter {:?} has no digest adjunct on this map; \
                                 regenerate the map to enable it on Oracle",
                                def.code
                            )));
                        };
                        let hc = format!("«c».{}", quote_ident(h));
                        Ok(format!(
                            "({hc} = {} AND {})",
                            bind_bytes(binds, digest(value)),
                            confirm_source_eq("«c»", col, cols, value, binds)
                        ))
                    }
                    Some("contains") => Err(StoreError::Unsupported(
                        ":contains without a folded column is not supported on this engine \
                         (no CLOB substring search is implemented)"
                            .to_string(),
                    )),
                    Some(m) => Err(StoreError::Unsupported(format!(
                        "unsupported modifier :{m}"
                    ))),
                };
            };
            let nc = format!("«c».{}", quote_ident(n));
            let folded = fold(value);
            match modifier {
                Some("exact") => {
                    let adj = adjunct_for(adjuncts, col);
                    let Some(h) = adj.and_then(|a| a.digest.as_deref()) else {
                        return Err(StoreError::Unsupported(format!(
                            "search parameter {:?} has no digest adjunct on this map",
                            def.code
                        )));
                    };
                    let hc = format!("«c».{}", quote_ident(h));
                    Ok(format!(
                        "({hc} = {} AND {})",
                        bind_bytes(binds, digest(value)),
                        confirm_source_eq("«c»", col, cols, value, binds)
                    ))
                }
                Some("contains") => {
                    if folded.chars().count() > 450 {
                        return Err(StoreError::Unsupported(
                            "folded string search term exceeds 450-character _norm bound; use :exact"
                                .to_string(),
                        ));
                    }
                    Ok(format!(
                        "{nc} LIKE {} ESCAPE '\\'",
                        bind_str(binds, &format!("%{}%", like_escape(&folded)))
                    ))
                }
                None | Some("text") => {
                    if folded.chars().count() > 450 {
                        return Err(StoreError::Unsupported(
                            "folded string search term exceeds 450-character _norm bound; use :exact"
                                .to_string(),
                        ));
                    }
                    let lo = bind_str(binds, &folded);
                    match prefix_upper(&folded) {
                        Some(hi) => Ok(format!(
                            "({nc} >= {lo} AND {nc} < {})",
                            bind_str(binds, &hi)
                        )),
                        None => Ok(format!("{nc} >= {lo}")),
                    }
                }
                Some(m) => Err(StoreError::Unsupported(format!(
                    "unsupported modifier :{m}"
                ))),
            }
        }
        TargetKind::Token { system, code } => {
            // `code`/`system` are frequently `ColTy::Text` (a bare/enumerated
            // code has no natural bound) — see `M14.23f`, which puts these
            // through the same `CLOB` wall as free text. Equality goes
            // through the digest adjunct, or on a map without one through the
            // same comparison that confirms a digest match.
            let code_h = adjunct_for(adjuncts, code).and_then(|a| a.digest.as_deref());
            let eq = |binds: &mut Vec<Bind>, src_col: &str, hash_col: Option<&str>, v: &str| {
                if let Some(h) = hash_col {
                    format!(
                        "(«c».{} = {} AND {})",
                        quote_ident(h),
                        bind_bytes(binds, digest(v)),
                        confirm_source_eq("«c»", src_col, cols, v, binds)
                    )
                } else if col_is_bool(cols, src_col) {
                    // A bare boolean code (`Patient.active`) is `NUMBER(1)`,
                    // never text — Oracle refuses to implicitly convert the
                    // string "true"/"false" to a number (`ORA-01722`).
                    match bool_token_as_i64(v) {
                        Some(n) => {
                            format!("«c».{} = {}", quote_ident(src_col), bind_i64(binds, n))
                        }
                        None => "1 = 0".to_string(),
                    }
                } else {
                    confirm_source_eq("«c»", src_col, cols, v, binds)
                }
            };
            let parts = split_pipes(raw, 2);
            match parts.get(1).map(|cv| (parts[0].as_str(), cv.as_str())) {
                None => Ok(eq(binds, code, code_h, value)),
                Some((sys, cv)) => {
                    let Some(sys_col) = system else {
                        return if sys.is_empty() {
                            Ok(eq(binds, code, code_h, cv))
                        } else {
                            Ok("1 = 0".to_string())
                        };
                    };
                    let sys_h = adjunct_for(adjuncts, sys_col).and_then(|a| a.digest.as_deref());
                    let sys_pred = if sys.is_empty() {
                        format!(
                            "«c».{} IS NULL",
                            quote_ident(sys_h.unwrap_or(sys_col.as_str()))
                        )
                    } else {
                        eq(binds, sys_col, sys_h, sys)
                    };
                    if cv.is_empty() && sys.is_empty() {
                        // `|` names neither part. It matches nothing, as on the
                        // other engines, where an empty code equals no code.
                        Ok("1 = 0".to_string())
                    } else if cv.is_empty() {
                        Ok(sys_pred)
                    } else {
                        let code_pred = eq(binds, code, code_h, cv);
                        Ok(format!("({sys_pred} AND {code_pred})"))
                    }
                }
            }
        }
        TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi } => {
            let lo_c = format!("«c».{}", quote_ident(lo));
            let hi_c = hi.as_ref().map(|h| {
                let sort = format!("«c».{}", quote_ident(h));
                match end_text {
                    Some(t) => period_end_instant(&sort, &format!("«c».{}", quote_ident(t))),
                    None => sort,
                }
            });
            // A point value covers the span of the precision it was written in
            // (F-119), so it has a last instant, read from its lexical column.
            let point_last = match (hi, end_text) {
                (None, Some(t)) => Some(period_end_instant(
                    &format!("CAST({lo_c} AS TIMESTAMP)"),
                    &format!("«c».{}", quote_ident(t)),
                )),
                _ => None,
            };
            date_pred(&lo_c, hi_c.as_deref(), point_last.as_deref(), value, binds)
        }
        TargetKind::Number { col } => {
            let (op, num) = number_term(value)?;
            Ok(numeric_pred(
                &stored_number(&format!("«c».{}", quote_ident(col))),
                op,
                num,
                |v| format!("TO_NUMBER({})", bind_str(binds, v)),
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
            let (op, num) = number_term(num)?;
            let mut pred = numeric_pred(
                &stored_number(&format!("«c».{}", quote_ident(vcol))),
                op,
                num,
                |v| format!("TO_NUMBER({})", bind_str(binds, v)),
            );
            if let (Some(sys), Some(sc)) = (sys.filter(|s| !s.is_empty()), system) {
                let sp = eq_text_col("«c»", sc, adjuncts, cols, sys, binds);
                pred = format!("({pred} AND {sp})");
            }
            if let (Some(u), Some(cc)) = (unit.filter(|s| !s.is_empty()), code) {
                let cp = eq_text_col("«c»", cc, adjuncts, cols, u, binds);
                pred = format!("({pred} AND {cp})");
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
            ReferenceMatch::Url(url) => Ok(eq_text_col("«c»", c_url, adjuncts, cols, url, binds)),
            ReferenceMatch::Typed { ty, id } => Ok(format!(
                "({} AND {})",
                eq_text_col("«c»", c_type, adjuncts, cols, ty, binds),
                eq_text_col("«c»", c_id, adjuncts, cols, id, binds),
            )),
            ReferenceMatch::IdInTypes { id } => Ok(format!(
                "({} AND {})",
                in_text_col("«c»", c_type, adjuncts, cols, types, binds),
                eq_text_col("«c»", c_id, adjuncts, cols, id, binds),
            )),
            ReferenceMatch::BareId(id) => Ok(eq_text_col("«c»", c_id, adjuncts, cols, id, binds)),
        },
        TargetKind::Uri { col } => {
            let _ = def;
            let adj = adjunct_for(adjuncts, col);
            match modifier {
                None => {
                    let mut parts = Vec::new();
                    if let Some(idx) = adj.and_then(|a| a.bounded.as_deref()) {
                        let idx_c = format!("«c».{}", quote_ident(idx));
                        let fb = bounded(value, 450);
                        if !fb.is_empty() {
                            parts.push(format!("{idx_c} = {}", bind_str(binds, &fb)));
                        }
                    }
                    if let Some(h) = adj.and_then(|a| a.digest.as_deref()) {
                        parts.push(format!(
                            "«c».{} = {}",
                            quote_ident(h),
                            bind_bytes(binds, digest(value))
                        ));
                    }
                    parts.push(confirm_source_eq("«c»", col, cols, value, binds));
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
                            let idx_c = format!("«c».{}", quote_ident(idx));
                            bounded_prefix_pred(&idx_c, value, binds)
                        });
                        let confirm = confirm_source_prefix("«c»", col, cols, value, binds);
                        Ok(match filter {
                            Some(f) => format!("({f} AND {confirm})"),
                            None => confirm,
                        })
                    } else {
                        let slash = format!("{value}/");
                        let filter = idx_col.and_then(|idx| {
                            let idx_c = format!("«c».{}", quote_ident(idx));
                            let fb = bounded(value, 450);
                            if fb.is_empty() {
                                None
                            } else if fb.chars().count() >= 450 {
                                Some(format!("{idx_c} = {}", bind_str(binds, &fb)))
                            } else {
                                let eq_f = format!("{idx_c} = {}", bind_str(binds, &fb));
                                bounded_prefix_pred(&idx_c, &slash, binds)
                                    .map(|p| format!("({eq_f} OR {p})"))
                            }
                        });
                        let confirm_eq = confirm_source_eq("«c»", col, cols, value, binds);
                        let confirm_pfx = confirm_source_prefix("«c»", col, cols, &slash, binds);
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
            &format!("«c».\"{low}\""),
            &format!("«c».\"{high}\""),
            |upper, v| {
                let (value, system, code) = if upper {
                    (high, high_system, high_code)
                } else {
                    (low, low_system, low_code)
                };
                let bound = fhir_oracle_map::model::SearchTarget {
                    table: t.table,
                    kind: TargetKind::Quantity {
                        value: value.clone(),
                        system: system.clone(),
                        code: code.clone(),
                    },
                    filter: Vec::new(),
                };
                target_pred(def, &bound, v, None, adjuncts, cols, None, binds)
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
    // Explicit format model: `date_range_utc(..., IsoNoZ)` always emits
    // exact 26-char `YYYY-MM-DDTHH:MM:SS.ffffff` UTC (no trailing `Z`), so
    // TO_TIMESTAMP never depends on session NLS_TIMESTAMP_FORMAT or fails
    // with ORA-01830 on full timestamps.
    let ts = |binds: &mut Vec<Bind>, v: &str| {
        format!(
            "TO_TIMESTAMP({}, 'YYYY-MM-DD\"T\"HH24:MI:SS.FF6')",
            bind_str(binds, v)
        )
    };
    let hi_val = match hi_val {
        Some(hi) => hi,
        // The range runs to the end of 9999, which no bound can follow (F-211).
        None => {
            let from_lo = || {
                let b = ts(binds, &lo_val);
                match hi_col {
                    Some(e) => format!("({e} >= {b} OR ({e} IS NULL AND {lo_col} IS NOT NULL))"),
                    None => format!("{lo_col} >= {b}"),
                }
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
    Ok(match (prefix, hi_col) {
        ("eq" | "ne", Some(e)) => {
            let hi_b = ts(binds, &hi_val);
            let lo_b = ts(binds, &lo_val);
            // A missing start or end of a Period is unbounded, but a Period
            // missing both is not there at all. The presence test stays
            // outside the negation, so `ne` does not match an absent value.
            let overlap = format!(
                "(({lo_col} IS NULL OR {lo_col} < {hi_b}) AND ({e} IS NULL OR {e} >= {lo_b}))"
            );
            let not = if prefix == "ne" { "NOT " } else { "" };
            format!("(({lo_col} IS NOT NULL OR {e} IS NOT NULL) AND {not}{overlap})")
        }
        ("eq" | "ne", None) => {
            let lo_b = ts(binds, &lo_val);
            let hi_b = ts(binds, &hi_val);
            let not = if prefix == "ne" { "NOT " } else { "" };
            match point_last {
                // Contained: it starts in the range and nothing it covers
                // reaches the end of the range.
                Some(last) => {
                    let hi_again = ts(binds, &hi_val);
                    format!(
                        "{not}({lo_col} >= {lo_b} AND {lo_col} < {hi_b} AND ({last}) < {hi_again})"
                    )
                }
                None => format!("{not}({lo_col} >= {lo_b} AND {lo_col} < {hi_b})"),
            }
        }
        ("lt" | "le", _) => {
            let bound = if prefix == "lt" { &lo_val } else { &hi_val };
            let b = ts(binds, bound);
            match hi_col {
                Some(e) => {
                    format!("({lo_col} < {b} OR ({lo_col} IS NULL AND {e} IS NOT NULL))")
                }
                None => format!("{lo_col} < {b}"),
            }
        }
        ("gt" | "ge", _) => {
            let bound = if prefix == "gt" { &hi_val } else { &lo_val };
            let b = ts(binds, bound);
            match hi_col {
                Some(e) => format!("({e} >= {b} OR ({e} IS NULL AND {lo_col} IS NOT NULL))"),
                None => match point_last {
                    Some(last) => format!("({last}) >= {b}"),
                    None => format!("{lo_col} >= {b}"),
                },
            }
        }
        ("sa", _) => format!("{lo_col} >= {}", ts(binds, &hi_val)),
        ("eb", _) => {
            let last = match (hi_col, point_last) {
                (None, Some(last)) => format!("({last})"),
                _ => hi_col.unwrap_or(lo_col).to_string(),
            };
            format!("{last} < {}", ts(binds, &lo_val))
        }
        (other, _) => {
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
        let map = fhir_oracle_map::model::RelMap::bundled("r5").expect("bundled map");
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
                // A token is compared by its digest, not its text.
                let hashed = format!("Bytes({:?})", &digest(part)[..]);
                assert!(
                    bound.contains(inner) || bound.contains(&hashed),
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
        use fhir_oracle_map::model::{RelMap, TargetKind};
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
                                q.sql.contains(&format!("{}{n}", ":")),
                                "{name}={value}: {}",
                                q.sql
                            );
                        }
                    }
                }
            }
        }
    }

    /// `|` names neither a system nor a code. Oracle reads an empty string as
    /// NULL, and this must not become "every identifier without a system".
    #[test]
    fn a_token_of_only_a_pipe_matches_nothing() {
        let map = fhir_oracle_map::model::RelMap::bundled("r5").expect("bundled map");
        let rm = &map.resources["Patient"];
        let params = [("identifier".to_string(), "|".to_string())];
        let q = build_search_sql(&map, rm, &params, 10, 0, &[], None).expect("compiles");
        assert!(q.sql.contains("1 = 0"), "{}", q.sql);
        assert!(!q.sql.contains("IS NULL"), "{}", q.sql);
    }

    /// P6.3c (F-171): a negative count or offset is refused, not compiled.
    #[test]
    fn a_negative_count_or_offset_is_refused() {
        let map = fhir_oracle_map::model::RelMap::bundled("r5").expect("bundled map");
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

#[cfg(test)]
mod confirm_tests {
    use super::*;

    /// U6 / U8: every `_h` digest equality predicate conjoins a confirming
    /// comparison against the source column (via chunked `TO_CLOB` for `CLOB`).
    #[test]
    fn digest_queries_always_confirm_against_source_column() {
        let map = fhir_oracle_map::model::RelMap::bundled("r5").expect("bundled map");
        let patient = &map.resources["Patient"];
        let vs = &map.resources["ValueSet"];

        let exact = build_search_sql(
            &map,
            patient,
            &[("family:exact".into(), "Smith".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("exact");
        assert!(exact.sql.contains("\"family_h\" ="), "{}", exact.sql);
        assert!(
            exact
                .sql
                .contains("DBMS_LOB.COMPARE(c0x.\"family\", TO_CLOB("),
            "{}",
            exact.sql
        );

        let token = build_search_sql(
            &map,
            patient,
            &[("identifier".into(), "urn:s|1".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("token");
        assert!(token.sql.contains("\"system_h\" ="), "{}", token.sql);
        assert!(token.sql.contains("\"value_h\" ="), "{}", token.sql);
        assert!(
            token
                .sql
                .contains("DBMS_LOB.COMPARE(c0x.\"system\", TO_CLOB("),
            "{}",
            token.sql
        );
        assert!(
            token
                .sql
                .contains("DBMS_LOB.COMPARE(c0x.\"value\", TO_CLOB("),
            "{}",
            token.sql
        );

        let uri = build_search_sql(
            &map,
            vs,
            &[("url".into(), "http://example.org/vs".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("uri");
        assert!(uri.sql.contains("\"url_idx\" ="), "{}", uri.sql);
        assert!(uri.sql.contains("\"url_h\" ="), "{}", uri.sql);
        assert!(
            uri.sql.contains("DBMS_LOB.COMPARE(p.\"url\", TO_CLOB("),
            "{}",
            uri.sql
        );

        let uri_below = build_search_sql(
            &map,
            vs,
            &[("url:below".into(), "http://example.org/vs".into())],
            10,
            0,
            &[],
            None,
        )
        .expect("uri:below");
        assert!(uri_below.sql.contains("\"url_idx\""), "{}", uri_below.sql);
        assert!(
            uri_below.sql.contains("DBMS_LOB.GETLENGTH(p.\"url\")")
                && uri_below
                    .sql
                    .contains("DBMS_LOB.COMPARE(p.\"url\", TO_CLOB("),
            "{}",
            uri_below.sql
        );

        // Strings longer than Oracle's 4,000-byte VARCHAR2 limit chunk cleanly on
        // UTF-8 boundaries into concatenated `TO_CLOB(:n)` expressions.
        let long_family = "é".repeat(2500);
        let long_q = build_search_sql(
            &map,
            patient,
            &[("family:exact".into(), long_family)],
            10,
            0,
            &[],
            None,
        )
        .expect("long exact");
        assert!(
            long_q.sql.contains("TO_CLOB(:2) || TO_CLOB(:3)"),
            "{}",
            long_q.sql
        );
    }
}
