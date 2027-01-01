//! DDL emission: the map, rendered as PostgreSQL CREATE statements.
//! Deterministic — same map, same statements, same order.

use std::fmt::Write as _;

use crate::model::{ColTy, RelMap, ResourceMap, Table, TableKind};

/// Does this dialect need the unbounded-string adjuncts (`U1`, `U9`)?
///
/// `text` is indexable and comparable directly, so U9 forbids the adjuncts.
///
/// The generator reads this to decide whether to put `<col>_idx` and `<col>_h`
/// in the map at all. `gen` is byte-identical across all six ports (`X15.1`);
/// this constant is in `ddl.rs`, which is the one file a dialect may own.
pub const TEXT_ADJUNCTS: bool = false;

/// Byte limit on the `{d1,d2,…}` ordinal image (`ords`), if any (`M3.4a`).
///
/// PostgreSQL binds `"ords"` as `smallint[]`, so the column has no 255-byte
/// string ceiling.
pub const ORDS_MAX_BYTES: Option<usize> = None;

/// Can this dialect **not** index or compare a column of this type as bound?
///
/// The second half of `U1a`'s trigger. The first — that a search reaches the
/// column — is the generator's to know; this is the dialect's, and only the two
/// together justify an adjunct.
///
/// This engine indexes and compares every bound type it emits, so `U1a`'s trigger never fires here.
///
/// Getting this wrong is not free in either direction. Return `true` too widely
/// and every boolean a token search touches grows a derived column nothing
/// reads; too narrowly and a search silently fails on the engine.
///
/// Every variant is listed rather than wildcarded, so adding a `ColTy` is a
/// compile error here and forces the decision instead of defaulting it.
pub fn needs_adjunct(ty: ColTy) -> bool {
    match ty {
        ColTy::Bool => false,
        ColTy::Int => false,
        ColTy::BigInt => false,
        ColTy::Numeric => false,
        ColTy::Text => false,
        ColTy::TextC => false,
        ColTy::TextIdx => false,
        ColTy::Digest => false,
        ColTy::Date => false,
        ColTy::Timestamptz => false,
        ColTy::Jsonb => false,
    }
}

pub fn col_sql(ty: ColTy) -> &'static str {
    match ty {
        ColTy::Bool => "boolean",
        ColTy::Int => "integer",
        ColTy::BigInt => "bigint",
        ColTy::Numeric => "numeric",
        ColTy::Text => "text",
        ColTy::TextC => "text COLLATE \"C\"",
        // U9: this port does not materialize adjuncts — `TEXT_ADJUNCTS` is
        // false, so a map generated here never carries these columns. The arms
        // exist because `col_sql` must be total; the types are what would be
        // correct if it ever did.
        ColTy::TextIdx => "text COLLATE \"C\"",
        ColTy::Digest => "bytea",
        ColTy::Date => "date",
        ColTy::Timestamptz => "timestamptz",
        ColTy::Jsonb => "jsonb",
    }
}

/// All statements to install one version's schema, in application order.
pub fn ddl(map: &RelMap) -> Vec<String> {
    ddl_in(map, &map.schema)
}

/// The same statements, targeting an explicit schema name (used to stage an
/// install under a temporary schema and rename it into place atomically).
pub fn ddl_in(map: &RelMap, schema: &str) -> Vec<String> {
    let mut out = Vec::new();
    let s = schema;
    out.push(format!("CREATE SCHEMA IF NOT EXISTS \"{s}\""));
    out.push(format!(
        "CREATE TABLE \"{s}\".\"fhir_postgresql_meta\" (\"key\" text PRIMARY KEY, \"value\" text NOT NULL)"
    ));
    out.extend(schema_wide_objects(s));
    for rm in map.resources.values() {
        for t in &rm.tables {
            out.push(create_table(s, rm, t));
            if t.kind == TableKind::History {
                out.extend(append_only_triggers(s, &t.name));
            }
        }
        out.extend(search_indexes(s, rm));
    }
    out
}

/// Objects that exist once per schema rather than once per resource, written
/// idempotently so that `init` and `init --upgrade` can both apply them.
///
/// The per-resource table diff in the store cannot see these — they are not
/// in the relational map — so an upgrade applies them explicitly.
#[must_use]
pub fn schema_wide_objects(s: &str) -> Vec<String> {
    let mut out = vec![access_log_table(s), countersign_table(s)];
    out.extend(access_log_indexes(s));
    out.push(append_only_guard(s));
    out
}

/// `ADD COLUMN IF NOT EXISTS` for a history table's audit envelope, so an
/// installed schema gains M3.15/M3.16 without a rewrite. Purely additive:
/// existing rows get `actor = 'unauthenticated'` and a null chain, which
/// `verify-audit` reports as "chain starts here", not as a break.
#[must_use]
pub fn history_audit_columns(schema: &str, table: &str) -> Vec<String> {
    [
        ("actor", "text NOT NULL DEFAULT 'unauthenticated'"),
        ("actor_source", "text"),
        ("client", "text"),
        ("request_id", "text"),
        ("reason", "text"),
        ("prev_hash", "bytea"),
        ("row_hash", "bytea"),
        // SHA3-256 alongside SHA-256 (spec M3.16a): a second chain in a
        // different design family, so one line of cryptanalysis cannot take
        // both. `prev_hash_sha3` is the SHA-3 chain's own predecessor link;
        // the two chains are independent and verified independently.
        ("prev_hash_sha3", "bytea"),
        ("row_hash_sha3", "bytea"),
        // The keyed tag, `<key-id>:<hex>`, or NULL when unkeyed. The key id
        // travels with the tag so a verifier can distinguish "signed with a
        // key I do not hold" from "tampered with" — different claims that
        // must never be conflated — and so rotating a key does not invalidate
        // every historical row at once.
        ("row_mac", "text"),
    ]
    .iter()
    .map(|(name, ty)| {
        format!("ALTER TABLE \"{schema}\".\"{table}\" ADD COLUMN IF NOT EXISTS \"{name}\" {ty}")
    })
    .collect()
}

/// The disclosure log (PR12.5): one row per read, not per change.
///
/// A store that records only mutations cannot answer "who looked at this
/// patient", which is the question an audit actually starts with.
fn access_log_table(s: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS \"{s}\".\"fhir_postgresql_access_log\" (\n\
         \x20 \"seq\" bigserial PRIMARY KEY,\n\
         \x20 \"ts\" timestamptz NOT NULL DEFAULT now(),\n\
         \x20 \"request_id\" text,\n\
         \x20 \"actor\" text NOT NULL,\n\
         \x20 \"actor_source\" text,\n\
         \x20 \"client\" text,\n\
         \x20 \"interaction\" text NOT NULL,\n\
         \x20 \"rtype\" text,\n\
         \x20 \"id\" text,\n\
         \x20 \"version_id\" bigint,\n\
         \x20 \"outcome\" text NOT NULL,\n\
         \x20 \"result_count\" bigint,\n\
         \x20 \"reason\" text\n\
         )"
    )
}

/// Counter-signatures over history rows, appended when a key is retired
/// (spec M3.16d).
///
/// A separate table rather than an update to `row_mac`, for two reasons.
/// History is append-only, and re-signing in place would be the application
/// doing exactly what the append-only guard exists to prevent. And the
/// original tag is evidence: replacing it destroys the record of what the
/// retired key attested, leaving no way to tell a legitimate re-signing from
/// a forged one.
fn countersign_table(s: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS \"{s}\".\"fhir_postgresql_countersign\" (\n\
         \x20 \"seq\" bigserial PRIMARY KEY,\n\
         \x20 \"rtype\" text NOT NULL,\n\
         \x20 \"id\" text NOT NULL,\n\
         \x20 \"version_id\" bigint NOT NULL,\n\
         \x20 \"row_mac\" text NOT NULL,\n\
         \x20 \"signed_at\" timestamptz NOT NULL DEFAULT now(),\n\
         \x20 \"actor\" text NOT NULL,\n\
         \x20 \"reason\" text NOT NULL,\n\
         \x20 UNIQUE (\"rtype\", \"id\", \"version_id\", \"row_mac\")\n\
         )"
    )
}

fn access_log_indexes(s: &str) -> Vec<String> {
    // The three questions an auditor asks: what happened to this patient,
    // what did this person see, and what happened in this window.
    vec![
        format!(
            "CREATE INDEX IF NOT EXISTS \"fhir_postgresql_access_log_subject_ix\" ON \"{s}\".\"fhir_postgresql_access_log\" (\"rtype\", \"id\", \"ts\")"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"fhir_postgresql_access_log_actor_ix\" ON \"{s}\".\"fhir_postgresql_access_log\" (\"actor\", \"ts\")"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"fhir_postgresql_access_log_ts_ix\" ON \"{s}\".\"fhir_postgresql_access_log\" (\"ts\")"
        ),
    ]
}

/// The function every history table's trigger calls (M3.17).
///
/// History is append-only in the database, not merely by convention: an
/// application bug cannot rewrite it, and escaping this is a deliberate DBA
/// act (`ALTER TABLE … DISABLE TRIGGER`) that leaves its own trace.
fn append_only_guard(s: &str) -> String {
    // UPDATE and TRUNCATE are never permitted: there is no legitimate reason
    // to rewrite a history row in place or to empty a history table.
    //
    // DELETE is permitted only inside a transaction that has set
    // `fhir_postgresql.erasure`, which is how `fhir-postgresql purge` performs a GDPR Art. 17
    // erasure (M3.18) — and which leaves a tombstone naming who did it. The
    // guard is therefore not a defence against the application itself, which
    // can set the flag; it is a defence against the far likelier accident of
    // ordinary code, a migration, or a stray `DELETE` touching history at all.
    format!(
        "CREATE OR REPLACE FUNCTION \"{s}\".\"fhir_postgresql_history_is_append_only\"() RETURNS trigger AS $$\n\
         BEGIN\n\
         \x20 IF TG_OP = 'DELETE' AND coalesce(current_setting('fhir_postgresql.erasure', true), '') = 'on' THEN\n\
         \x20   RETURN OLD;\n\
         \x20 END IF;\n\
         \x20 RAISE EXCEPTION 'fhir-postgresql: % on %.% is forbidden; history is append-only (spec M3.17)',\n\
         \x20   TG_OP, TG_TABLE_SCHEMA, TG_TABLE_NAME;\n\
         END;\n\
         $$ LANGUAGE plpgsql"
    )
}

/// The triggers that make one history table append-only (M3.17, M14.19).
///
/// Two, because PostgreSQL fires row triggers for `UPDATE` and `DELETE` but
/// only a statement trigger for `TRUNCATE`.
#[must_use]
pub fn append_only_triggers(s: &str, table: &str) -> Vec<String> {
    [
        ("append_only_trg", "UPDATE OR DELETE", "ROW"),
        ("no_truncate_trg", "TRUNCATE", "STATEMENT"),
    ]
    .iter()
    .map(|(suffix, events, level)| {
        let name = index_name(table, &[suffix]);
        format!(
            "CREATE OR REPLACE TRIGGER \"{name}\" BEFORE {events} ON \"{s}\".\"{table}\" \
             FOR EACH {level} EXECUTE FUNCTION \"{s}\".\"fhir_postgresql_history_is_append_only\"()"
        )
    })
    .collect()
}

/// How many characters of a text column a search index holds (`M14.23a`).
///
/// PostgreSQL refuses a B-tree entry over 2,704 bytes, and FHIR does not limit
/// the length of a string, an identifier, a URI or a reference. The widest
/// search index has two text columns, so at four bytes a character this bound
/// always fits. It is part of each index's name: a new value makes new indexes.
pub const INDEX_PREFIX_CHARS: usize = 256;

/// The indexed form of a text expression. A predicate must spell it exactly
/// this way for the planner to use the index.
#[must_use]
pub fn index_prefix(expr: &str) -> String {
    format!("left({expr}, {INDEX_PREFIX_CHARS})")
}

/// Whether `col` is a text column of `t`, which an index holds only a prefix of.
#[must_use]
pub fn is_text_col(t: &Table, col: &str) -> bool {
    t.cols
        .iter()
        .any(|c| c.name == col && matches!(c.ty, ColTy::Text | ColTy::TextC | ColTy::TextIdx))
}

/// One search index (P6.4).
#[derive(Debug, Clone)]
pub struct SearchIndex {
    pub name: String,
    pub table: String,
    pub sql: String,
    /// The name this index had when it held whole text columns. An upgrade
    /// drops that index, because it refuses long values (`M14.23a`).
    pub supersedes: Option<String>,
}

/// The statements that create [`search_index_defs`].
pub fn search_indexes(schema: &str, rm: &ResourceMap) -> Vec<String> {
    search_index_defs(schema, rm)
        .into_iter()
        .map(|i| i.sql)
        .collect()
}

/// One index per distinct search-target column set (P6.4). Index names share
/// the relation namespace with tables, so they get a `_ix` suffix and the
/// same 63-byte discipline. A text column is indexed by its prefix.
#[must_use]
pub fn search_index_defs(schema: &str, rm: &ResourceMap) -> Vec<SearchIndex> {
    use crate::model::TargetKind;
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for def in &rm.search {
        for t in &def.targets {
            let cols: Vec<&str> = match &t.kind {
                // Index the folded column when there is one: it is what every
                // modifier except `:exact` actually compares.
                TargetKind::Str { col, norm } => vec![norm.as_deref().unwrap_or(col)],
                TargetKind::Number { col } | TargetKind::Uri { col } => {
                    vec![col]
                }
                TargetKind::Token { system, code } => match system {
                    Some(s) => vec![code, s],
                    None => vec![code],
                },
                TargetKind::Date { lo, hi } | TargetKind::TimingDate { lo, hi } => match hi {
                    Some(h) => vec![lo, h],
                    None => vec![lo],
                },
                TargetKind::Quantity { value, .. } => vec![value],
                TargetKind::Range { low, high, .. } => vec![low, high],
                TargetKind::Reference { c_type, c_id, .. } => vec![c_type, c_id],
                TargetKind::BoolPresence { bool_col, .. } => vec![bool_col],
            };
            let def = &rm.tables[crate::model::index(t.table)];
            let table = &def.name;
            let key = format!("{table}:{}", cols.join(","));
            if !seen.insert(key) {
                continue;
            }
            let whole = index_name(table, &cols);
            // Releases that indexed whole columns led with the system.
            let released = match &t.kind {
                TargetKind::Token {
                    system: Some(s),
                    code,
                } => index_name(table, &[s, code]),
                _ => whole.clone(),
            };
            let bounded = cols.iter().any(|c| is_text_col(def, c));
            let (name, supersedes) = if bounded {
                let bound = format!("left{INDEX_PREFIX_CHARS}");
                let named: Vec<&str> = cols.iter().copied().chain([bound.as_str()]).collect();
                (index_name(table, &named), Some(released))
            } else {
                (whole, None)
            };
            let collist: Vec<String> = cols
                .iter()
                .map(|c| {
                    let quoted = format!("\"{c}\"");
                    if is_text_col(def, c) {
                        index_prefix(&quoted)
                    } else {
                        quoted
                    }
                })
                .collect();
            out.push(SearchIndex {
                sql: format!(
                    "CREATE INDEX \"{name}\" ON \"{schema}\".\"{table}\" ({})",
                    collist.join(", ")
                ),
                name,
                table: table.clone(),
                supersedes,
            });
        }
    }
    // `_lastUpdated`, and `_history` over a type or the whole system. The
    // second column is the order a history page is read in.
    let mut timed = vec![(&rm.base_table().name, vec!["last_updated"])];
    if let Some((_, hist)) = rm.find_table(TableKind::History) {
        timed.push((&hist.name, vec!["last_updated", "version_id"]));
    }
    for (table, cols) in timed {
        let name = index_name(table, &cols);
        out.push(SearchIndex {
            sql: format!(
                "CREATE INDEX \"{name}\" ON \"{schema}\".\"{table}\" (\"{}\")",
                cols.join("\", \"")
            ),
            name,
            table: table.clone(),
            supersedes: None,
        });
    }
    out
}

/// The names of the token indexes that led with the system, as releases before
/// 0.7.1 created them. [`search_index_defs`] replaces each (M14.32).
#[must_use]
pub fn superseded_indexes(schema: &str, rm: &ResourceMap) -> Vec<String> {
    use crate::model::TargetKind;
    let mut current = std::collections::BTreeSet::new();
    let mut old = std::collections::BTreeSet::new();
    for ix in search_index_defs(schema, rm) {
        old.extend(ix.supersedes);
        current.insert(ix.name);
    }
    let bound = format!("left{INDEX_PREFIX_CHARS}");
    for t in rm.search.iter().flat_map(|def| &def.targets) {
        if let TargetKind::Token {
            system: Some(s),
            code,
        } = &t.kind
        {
            let table = &rm.tables[crate::model::index(t.table)].name;
            old.insert(index_name(table, &[s, code, &bound]));
        }
    }
    old.difference(&current).cloned().collect()
}

fn index_name(table: &str, cols: &[&str]) -> String {
    let full = format!("{table}_{}_ix", cols.join("_"));
    if full.len() <= 63 {
        return full;
    }
    // FNV-1a of the full name keeps truncated names unique and stable. FNV is
    // defined modulo 2^64, so the hash comes from the vetted `fnv` crate
    // (RCA-EXC-3) rather than from wrapping arithmetic written here.
    let mut hasher = fnv::FnvHasher::default();
    std::hash::Hasher::write(&mut hasher, full.as_bytes());
    let h = std::hash::Hasher::finish(&hasher);
    let hex = format!("{h:016x}");
    let keep: String = full.chars().take(63 - 17).collect();
    format!("{keep}_{hex}")
}

pub fn create_table(schema: &str, rm: &ResourceMap, t: &Table) -> String {
    let base = &rm.base_table().name;
    let mut sql = format!("CREATE TABLE \"{schema}\".\"{}\" (\n", t.name);
    match t.kind {
        TableKind::Base => {
            sql.push_str("  \"id\" text PRIMARY KEY,\n");
            sql.push_str("  \"version_id\" bigint NOT NULL,\n");
            sql.push_str("  \"last_updated\" timestamptz NOT NULL");
            push_data_cols(&mut sql, t);
        }
        TableKind::Elem => {
            let _ = write!(
                sql,
                "  \"rid\" text NOT NULL REFERENCES \"{schema}\".\"{base}\" (\"id\") ON DELETE CASCADE,\n  \"ords\" smallint[] NOT NULL"
            );
            push_data_cols(&mut sql, t);
            sql.push_str(",\n  PRIMARY KEY (\"rid\", \"ords\")");
        }
        TableKind::Ext => {
            let _ = write!(
                sql,
                "  \"rid\" text NOT NULL REFERENCES \"{schema}\".\"{base}\" (\"id\") ON DELETE CASCADE,\n\
                 \x20 \"path\" text NOT NULL,\n\
                 \x20 \"ords\" smallint[] NOT NULL,\n\
                 \x20 \"modifier\" boolean NOT NULL,\n\
                 \x20 \"ext_ord\" smallint NOT NULL,\n\
                 \x20 \"url\" text,\n\
                 \x20 \"leaf\" text NOT NULL,\n\
                 \x20 \"v_kind\" char(1) NOT NULL,\n\
                 \x20 \"v_text\" text,\n\
                 \x20 \"v_num\" numeric,\n\
                 \x20 \"v_bool\" boolean",
            );
            push_adjunct_cols(&mut sql, t);
            let _ = write!(
                sql,
                ",\n  PRIMARY KEY (\"rid\", \"path\", \"ords\", \"modifier\", \"ext_ord\", \"leaf\")"
            );
        }
        TableKind::Deep => {
            let _ = write!(
                sql,
                "  \"rid\" text NOT NULL REFERENCES \"{schema}\".\"{base}\" (\"id\") ON DELETE CASCADE,\n\
                 \x20 \"path\" text NOT NULL,\n\
                 \x20 \"ords\" smallint[] NOT NULL,\n\
                 \x20 \"leaf\" text NOT NULL,\n\
                 \x20 \"v_kind\" char(1) NOT NULL,\n\
                 \x20 \"v_text\" text,\n\
                 \x20 \"v_num\" numeric,\n\
                 \x20 \"v_bool\" boolean",
            );
            push_adjunct_cols(&mut sql, t);
            let _ = write!(
                sql,
                ",\n  PRIMARY KEY (\"rid\", \"path\", \"ords\", \"leaf\")"
            );
        }
        TableKind::Contained => {
            let _ = write!(
                sql,
                "  \"rid\" text NOT NULL REFERENCES \"{schema}\".\"{base}\" (\"id\") ON DELETE CASCADE,\n\
                 \x20 \"ord\" smallint NOT NULL,\n\
                 \x20 \"resource\" jsonb NOT NULL,\n\
                 \x20 PRIMARY KEY (\"rid\", \"ord\")"
            );
        }
        TableKind::History => {
            // The audit envelope (M3.15) and the hash chain (M3.16) live on
            // the same row as the change they describe, written by the same
            // statement inside the same transaction: an audit record that can
            // be lost independently of its change is not an audit record.
            let _ = write!(
                sql,
                "  \"id\" text NOT NULL,\n\
                 \x20 \"version_id\" bigint NOT NULL,\n\
                 \x20 \"last_updated\" timestamptz NOT NULL,\n\
                 \x20 \"op\" char(1) NOT NULL,\n\
                 \x20 \"resource\" jsonb,\n\
                 \x20 \"actor\" text NOT NULL DEFAULT 'unauthenticated',\n\
                 \x20 \"actor_source\" text,\n\
                 \x20 \"client\" text,\n\
                 \x20 \"request_id\" text,\n\
                 \x20 \"reason\" text,\n\
                 \x20 \"prev_hash\" bytea,\n\
                 \x20 \"row_hash\" bytea,\n\
                 \x20 \"prev_hash_sha3\" bytea,\n\
                 \x20 \"row_hash_sha3\" bytea,\n\
                 \x20 \"row_mac\" text,\n\
                 \x20 PRIMARY KEY (\"id\", \"version_id\")"
            );
        }
    }
    sql.push_str("\n)");
    sql
}

/// Emit the `U1` adjuncts a fixed-shape table carries.
///
/// `Ext` and `Deep` hardcode their data columns, so `push_data_cols` never sees
/// them, and the adjunct columns the generator attached to `url`, `leaf` and
/// `v_text` would never reach the schema — leaving the map describing columns
/// the database does not have (**F-46**).
///
/// This writes nothing on a dialect that indexes its unbounded text type,
/// because `add_adjunct_columns` attached nothing there (`U9`). It must be
/// called *before* the trailing key and constraint clauses: SQLite requires
/// every column definition to precede them.
fn push_adjunct_cols(sql: &mut String, t: &Table) {
    for a in &t.adjunct_cols {
        if let Some(n) = &a.bounded {
            let _ = write!(sql, ",\n  \"{n}\" {}", col_sql(ColTy::TextIdx));
        }
        if let Some(n) = &a.digest {
            let _ = write!(sql, ",\n  \"{n}\" {}", col_sql(ColTy::Digest));
        }
    }
}

fn push_data_cols(sql: &mut String, t: &Table) {
    for c in &t.cols {
        let _ = write!(sql, ",\n  \"{}\" {}", c.name, col_sql(c.ty));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This dialect needs no adjuncts, but a map that names some must get them.
    #[test]
    fn adjunct_columns_named_by_a_map_are_emitted() {
        for ty in [ColTy::Text, ColTy::Numeric, ColTy::Jsonb, ColTy::Bool] {
            assert!(!needs_adjunct(ty), "{ty:?}");
        }
        let table = Table {
            name: "t".into(),
            kind: TableKind::Ext,
            path: String::new(),
            cols: Vec::new(),
            norm_cols: Vec::new(),
            adjunct_cols: vec![
                crate::model::Adjuncts {
                    source: "s".into(),
                    bounded: Some("s_idx".into()),
                    digest: Some("s_h".into()),
                },
                crate::model::Adjuncts {
                    source: "n".into(),
                    bounded: None,
                    digest: None,
                },
            ],
        };
        let mut sql = String::new();
        push_adjunct_cols(&mut sql, &table);
        assert_eq!(sql, ",\n  \"s_idx\" text COLLATE \"C\",\n  \"s_h\" bytea");
    }

    /// `L3`: the engine MUST NOT emit a SQL folding function.
    ///
    /// This port carried `fhir_postgresql_norm` — the pre-`P6.6` design — as a
    /// `pub fn` that nothing ever called, long after folding moved into Rust
    /// (`fold.rs`, `P6.6`, `L1`). The other five ports had already dropped it
    /// and grown this guard; audit **F-18** was that this one had not.
    ///
    /// The risk `L3` exists to prevent is a *second definition of string
    /// equality* — one in SQL and one in Rust, which must then agree for every
    /// codepoint in Unicode. A folding function reachable from the schema is an
    /// invitation to write a query against it.
    #[test]
    fn schema_wide_objects_do_not_emit_a_folding_function() {
        let all = schema_wide_objects("r5").join("\n");
        assert!(!all.contains("_norm"), "a folding function survived: {all}");
        assert!(!all.contains("unaccent"), "unaccent dependency survived");
        assert!(
            !all.contains("normalize("),
            "SQL-side normalization survived"
        );
    }

    /// The one function this port *does* emit, so the guard above cannot pass
    /// by accident if `schema_wide_objects` ever returns nothing.
    ///
    /// Unlike the sibling ports, PostgreSQL's append-only guard is a `plpgsql`
    /// trigger function, so "emits no function at all" would be the wrong
    /// assertion here — `L3` prohibits a *folding* function specifically.
    #[test]
    fn the_append_only_guard_is_still_emitted() {
        let all = schema_wide_objects("r5").join("\n");
        assert!(all.contains("fhir_postgresql_history_is_append_only"));
        assert!(all.contains("LANGUAGE plpgsql"));
    }
}

#[cfg(test)]
mod search_index_tests {
    use super::*;

    /// `M14.23a`: no search index holds a whole text column, every index name
    /// is unique and legal, and no superseded name is one still in use.
    #[test]
    fn every_search_index_bounds_its_text_columns() {
        let mut bounded = 0;
        for version in RelMap::bundled_versions() {
            let map = RelMap::bundled(version).expect("bundled map");
            let mut names = std::collections::BTreeSet::new();
            let mut superseded = std::collections::BTreeSet::new();
            for rm in map.resources.values() {
                for ix in search_index_defs("s", rm) {
                    assert!(ix.name.len() <= 63, "{}", ix.name);
                    let t = rm
                        .tables
                        .iter()
                        .find(|t| t.name == ix.table)
                        .expect("table");
                    let (_, cols) = ix
                        .sql
                        .rsplit_once(&format!("\"{}\" (", t.name))
                        .expect("cols");
                    for c in t.cols.iter().filter(|c| is_text_col(t, &c.name)) {
                        let quoted = format!("\"{}\"", c.name);
                        assert_eq!(
                            cols.matches(&quoted).count(),
                            cols.matches(&index_prefix(&quoted)).count(),
                            "{}",
                            ix.sql
                        );
                    }
                    if let Some(old) = ix.supersedes {
                        superseded.insert(old);
                        bounded += 1;
                    }
                    assert!(names.insert(ix.name.clone()), "duplicate {}", ix.name);
                }
            }
            assert!(
                names.is_disjoint(&superseded),
                "{version}: a name is reused"
            );
        }
        assert!(bounded > 0, "no text index checked");
    }

    /// `P6.4`, M14.32: a token index leads with the code, and an upgrade drops
    /// both forms of the one that led with the system.
    #[test]
    fn a_token_index_leads_with_the_code() {
        for version in RelMap::bundled_versions() {
            let map = RelMap::bundled(version).expect("bundled map");
            for rm in map.resources.values() {
                let all = search_index_defs("s", rm);
                for old in superseded_indexes("s", rm) {
                    assert!(all.iter().all(|ix| ix.name != old), "{version}: {old}");
                }
            }
            let patient = &map.resources["Patient"];
            let code_first = "CREATE INDEX \"patient_identifier_value_system_left256_ix\" \
                              ON \"s\".\"patient_identifier\" (left(\"value\", 256), ";
            assert!(search_indexes("s", patient).join("\n").contains(code_first));
            let old = superseded_indexes("s", patient);
            for name in [
                "patient_identifier_system_value_ix",
                "patient_identifier_system_value_left256_ix",
            ] {
                assert!(old.iter().any(|o| o == name), "{version}: {name}");
            }
        }
    }

    /// `P6.4`: `_lastUpdated` and `_history` are read from an index.
    #[test]
    fn last_updated_is_indexed_on_base_and_history_tables() {
        for version in RelMap::bundled_versions() {
            let map = RelMap::bundled(version).expect("bundled map");
            for (rtype, rm) in &map.resources {
                let all = search_indexes("s", rm).join("\n");
                let (_, hist) = rm.find_table(TableKind::History).expect("history");
                for (table, cols) in [
                    (&rm.base_table().name, "\"last_updated\""),
                    (&hist.name, "\"last_updated\", \"version_id\""),
                ] {
                    let want = format!("ON \"s\".\"{table}\" ({cols})");
                    assert!(all.contains(&want), "{version} {rtype}: {want}");
                }
            }
        }
    }

    /// `M3.17`: a history table refuses `TRUNCATE` as well as row changes.
    #[test]
    fn both_append_only_triggers_are_emitted() {
        let all = append_only_triggers("r5", "patient_history").join("\n");
        assert!(all.contains("BEFORE UPDATE OR DELETE ON"), "{all}");
        assert!(all.contains("BEFORE TRUNCATE ON"), "{all}");
        assert!(all.contains("FOR EACH STATEMENT"), "{all}");
    }
}

#[cfg(test)]
mod index_name_tests {
    use super::index_name;

    #[test]
    fn a_short_name_is_kept_as_is() {
        assert_eq!(index_name("patient", &["name"]), "patient_name_ix");
    }

    #[test]
    fn a_long_name_gets_the_fnv_1a_suffix_it_always_had() {
        // 74 bytes, so it is truncated to 46 characters plus the 64-bit FNV-1a
        // of the full name. The expected value was computed independently with
        // the textbook loop (offset 0xcbf29ce484222325, prime 0x100000001b3,
        // mod 2^64): the stored schema's names must not change.
        let got = index_name(
            "observation",
            &[
                "component",
                "value",
                "codeable",
                "concept",
                "coding",
                "system",
                "code",
                "display",
            ],
        );
        assert_eq!(
            got,
            "observation_component_value_codeable_concept_c_df43b93e8b10b8b8"
        );
    }

    #[test]
    fn ords_max_bytes_matches_ddl_column_type() {
        assert_eq!(super::ORDS_MAX_BYTES, None);
        let rm = crate::model::ResourceMap {
            name: "Patient".into(),
            tables: vec![crate::model::Table {
                name: "patient".into(),
                kind: crate::model::TableKind::Base,
                path: "Patient".into(),
                cols: vec![],
                norm_cols: vec![],
                adjunct_cols: vec![],
            }],
            nodes: vec![],
            root: 0,
            search: vec![],
            path_bound: 0,
            value_sets: vec![],
        };
        for (kind, name) in [
            (crate::model::TableKind::Elem, "patient_item"),
            (crate::model::TableKind::Ext, "patient_ext"),
            (crate::model::TableKind::Deep, "patient_deep"),
        ] {
            let t = crate::model::Table {
                name: name.into(),
                kind,
                path: String::new(),
                cols: vec![],
                norm_cols: vec![],
                adjunct_cols: vec![],
            };
            let sql = super::create_table("r5", &rm, &t);
            assert!(sql.contains("\"ords\" smallint[] NOT NULL"), "{sql}");
        }
    }
}
