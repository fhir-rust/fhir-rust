//! Full-corpus round trip: every example shipped with the FHIR
//! specifications (examples-json.zip), when a corpus directory is present.
//! Set FHIR_POSTGRESQL_CORPUS_DIR to a directory containing r5/, r4/, stu3/
//! subdirectories of raw example JSON files.

use std::collections::HashMap;
use std::path::PathBuf;

use fhir_postgresql_map::error::ShredError;
use fhir_postgresql_map::reconstruct::{InRow, ReconIn, reconstruct};
use fhir_postgresql_map::shred::{MISSING_REQUIRED, SqlVal, is_fhir_id, shred, without_required};
use serde_json::Value;

/// Where the FHIR example corpus lives, if it has been fetched.
///
/// `FHIR_POSTGRESQL_CORPUS_DIR` first, then `corpus/` beside the workspace root —
/// the same name and layout the CI fetch step creates, so a local run and a
/// CI run look for it in the same place.
///
/// The previous fallback was an absolute path into one machine's temporary
/// scratchpad. It resolved nowhere in CI, so this test silently skipped
/// there, and on the one machine where the directory survived it resolved to
/// an *empty* corpus — which failed the `total > 1000` assertion with
/// "expected a real corpus" rather than skipping. A hardcoded absolute path
/// makes a test pass, fail, or vanish depending on whose disk it runs on.
fn corpus_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("FHIR_POSTGRESQL_CORPUS_DIR") {
        // Explicit intent: exists-but-empty fails loudly below.
        return Some(PathBuf::from(dir));
    }
    let fetched = workspace_root().join("corpus");
    if fetched.exists() {
        return Some(fetched);
    }
    // This monorepo: the model family always ships the *definitions*, but
    // the example corpora beside them are fetched and git-ignored — so the
    // directory existing proves nothing. Require at least one example set
    // before selecting it, or a fresh checkout selects an examples-less
    // tree and trips the emptiness guard (found by the first hosted CI
    // run, F-88's cousin). Without this candidate at all, the 7,400 local
    // examples never ran — the F-39 class; both edges matter.
    let model = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fhir/doc/fhir-specifications"
    ));
    ["r5", "r4", "r3", "stu3"]
        .iter()
        .any(|v| model.join(v).join("fhir-examples-json").exists())
        .then_some(model)
}

/// The workspace root, derived from this crate's manifest rather than the
/// current directory, which `cargo test` does not guarantee.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Where the FHIR definition bundles live, if they have been fetched.
///
/// `FHIR_POSTGRESQL_SPEC_DIR` first, then `spec-cache/` beside the workspace root, to
/// match the CI fetch step. The previous fallback pointed into a sibling
/// checkout in one developer's home directory.
fn spec_root() -> Option<PathBuf> {
    let candidates = [
        std::env::var("FHIR_POSTGRESQL_SPEC_DIR")
            .ok()
            .map(PathBuf::from),
        Some(workspace_root().join("spec-cache")),
        // This monorepo: the model family ships the definitions and the full
        // example corpus under `<ver>/`. Without this candidate the test
        // skipped here as well — 7,400 examples that never ran, the same class
        // of defect as F-39.
        Some(PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fhir/doc/fhir-specifications"
        ))),
    ];
    candidates.into_iter().flatten().find(|p| p.exists())
}

fn to_recon(rm: &fhir_postgresql_map::ResourceMap, out: &fhir_postgresql_map::ShredOut) -> ReconIn {
    let mut tables: Vec<Vec<InRow>> = vec![Vec::new(); rm.tables.len()];
    for row in &out.rows {
        let mut cols = HashMap::new();
        for (name, val) in &row.cols {
            let text = match val {
                SqlVal::Bool(b) => b.to_string(),
                SqlVal::Int(n) => n.to_string(),
                SqlVal::Num(s) | SqlVal::Text(s) | SqlVal::Ts(s) | SqlVal::Date(s) => s.clone(),
                SqlVal::Jsonb(s) => s.clone(),
                // U3: adjuncts are derived and the reconstructor must never
                // read them. Skipping here is not a convenience — it is the
                // assertion: if a Bytes column ever reached reconstruction,
                // round-trip would be deciding on a value the resource never
                // contained.
                SqlVal::Bytes(_) => continue,
            };
            cols.insert(name.clone(), text);
        }
        tables[row.table as usize].push(InRow {
            ords: row.ords.clone(),
            cols,
        });
    }
    ReconIn {
        tables,
        ext: out.ext.clone(),
        deep: out.deep.clone(),
        contained: out.contained.clone(),
    }
}

fn sem_eq(a: &Value, b: &Value, path: &str, diffs: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => {
            for (k, va) in ma {
                match mb.get(k) {
                    Some(vb) => sem_eq(va, vb, &format!("{path}.{k}"), diffs),
                    None => diffs.push(format!("{path}.{k}: missing in reconstruction")),
                }
            }
            for k in mb.keys() {
                if !ma.contains_key(k) {
                    diffs.push(format!("{path}.{k}: extra in reconstruction"));
                }
            }
        }
        (Value::Array(aa), Value::Array(ab)) => {
            if aa.len() != ab.len() {
                diffs.push(format!("{path}: array length {} vs {}", aa.len(), ab.len()));
                return;
            }
            for (i, (va, vb)) in aa.iter().zip(ab).enumerate() {
                sem_eq(va, vb, &format!("{path}[{i}]"), diffs);
            }
        }
        _ => {
            if a != b {
                diffs.push(format!("{path}: {a} vs {b}"));
            }
        }
    }
}

/// Published examples that violate their own release's minimum cardinality,
/// which `V9.1` therefore refuses: `(release, file-name fragment, missing
/// path)`. Each rule names a whole generated family rather than 354 files,
/// and each must still match at least one rejection, so a rule cannot
/// outlive the examples it excuses. Their round-trip fidelity is still
/// checked, through a map with the cardinality flags cleared.
///
/// - HL7's generated `*-questionnaire` examples (R3, R4) nest items with no
///   `linkId` (`Questionnaire.item.linkId` is 1..1).
/// - The SearchParameter examples generated for core extensions
///   (`*-extensions-<Type>-<name>.json`: CodeSystem, ValueSet, Location,
///   Organization; R3, R4) have no `base` (`SearchParameter.base` is 1..*).
///
/// Verified 2026-11-26 by reading the files: the elements really are absent.
const KNOWN_INVALID: &[(&str, &str, &str)] = &[
    ("r3", "-questionnaire(qs1).json", "item.item.linkId"),
    ("r4", "-questionnaire.json", "item.item.linkId"),
    ("r3", "-extensions-", "base"),
    ("r4", "-extensions-", "base"),
];

/// Published examples whose resource id breaks the FHIR® `id` production that
/// `db:R4.6` enforces: `(release, file name)`. Each must be refused for that
/// reason, and is then round-tripped under a valid id, so its content is still
/// checked. Each must still be found, so an entry cannot outlive its example.
///
/// - R4's `questionnaireresponse-extensions-QuestionnaireResponse-item-subject`
///   has that 67-character string as its id; the limit is 64.
///
/// Verified 2026-12-12 by reading the file (F-173).
const KNOWN_BAD_ID: &[(&str, &str)] = &[(
    "r4",
    "questionnaireresponse-extensions-QuestionnaireResponse-item-subject.json",
)];

/// Set in CI, where a corpus that was not fetched is a failure and not a skip.
fn corpus_required() -> bool {
    std::env::var_os("FHIR_POSTGRESQL_REQUIRE_CORPUS").is_some()
}

#[test]
fn roundtrip_full_corpus() {
    let (Some(corpus), Some(spec)) = (corpus_root(), spec_root()) else {
        assert!(!corpus_required(), "the corpus or the spec dir is missing");
        eprintln!("skipping: corpus or spec dir missing");
        return;
    };
    let mut all_failures: Vec<String> = Vec::new();
    let mut total = 0usize;
    let mut rule_hits = vec![0usize; KNOWN_INVALID.len()];
    let mut bad_id_hits = vec![0usize; KNOWN_BAD_ID.len()];
    for (cdir, sdir, schema) in [("stu3", "r3", "r3"), ("r4", "r4", "r4"), ("r5", "r5", "r5")] {
        // Two layouts. A fetched corpus uses `stu3/`, `r4/`, `r5/` holding raw
        // JSON; this monorepo nests them as `<ver>/fhir-examples-json`. The
        // nested form is checked FIRST because the outer names collide: in the
        // monorepo `<corpus>/r4` exists as the *version* directory, holds no
        // JSON, and would otherwise yield "0 examples, 0 failures" — a pass
        // that tested nothing.
        let nested = corpus.join(sdir).join("fhir-examples-json");
        let ex = if nested.exists() {
            nested
        } else {
            corpus.join(cdir)
        };
        let defs = spec.join(sdir).join("fhir-definitions-json");
        if !ex.exists() || !defs.exists() {
            assert!(
                !corpus_required(),
                "{sdir}: its examples or its definitions are missing"
            );
            continue;
        }
        let map = fhir_postgresql_gen::generate(&defs, schema).expect("generate");
        let mut entries: Vec<_> = std::fs::read_dir(&ex)
            .expect("dir")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        entries.sort();
        let mut count = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for path in entries {
            let bytes = std::fs::read(&path).expect("read");
            let Ok(mut v): Result<Value, _> = serde_json::from_slice(&bytes) else {
                continue;
            };
            let Some(rt) = v.get("resourceType").and_then(Value::as_str) else {
                continue;
            };
            let Some(rm) = map.resources.get(rt) else {
                // Conformance/abstract artifacts not in the concrete set.
                continue;
            };
            count += 1;
            let name = path
                .file_name()
                .expect("name")
                .to_string_lossy()
                .to_string();
            if let Some(id) = v.get("id").and_then(Value::as_str).map(str::to_string)
                && !is_fhir_id(&id)
            {
                let Some(known) = KNOWN_BAD_ID
                    .iter()
                    .position(|(r, file)| *r == sdir && *file == name)
                else {
                    failures.push(format!("{name}: id breaks R4.6 (not a known-bad id)"));
                    continue;
                };
                bad_id_hits[known] += 1;
                match shred(rm, &v) {
                    Err(ShredError::At { path, msg }) if path == "id" && msg.contains("R4.6") => {}
                    other => {
                        failures.push(format!("{name}: a bad id was not refused: {other:?}"));
                        continue;
                    }
                }
                v["id"] = Value::String(id.chars().take(64).collect());
            }
            let relaxed;
            let (rm, out) = match shred(rm, &v) {
                Ok(o) => (rm, o),
                Err(ShredError::At { path, msg }) if msg == MISSING_REQUIRED => {
                    let rule = KNOWN_INVALID
                        .iter()
                        .position(|(r, frag, p)| *r == sdir && name.contains(frag) && *p == path);
                    let Some(rule) = rule else {
                        failures.push(format!(
                            "{name}: shred: {path}: {msg} (not a known-invalid example)"
                        ));
                        continue;
                    };
                    rule_hits[rule] += 1;
                    relaxed = without_required(rm);
                    match shred(&relaxed, &v) {
                        Ok(o) => (&relaxed, o),
                        Err(e) => {
                            failures.push(format!("{name}: shred (cardinality relaxed): {e}"));
                            continue;
                        }
                    }
                }
                Err(e) => {
                    failures.push(format!("{name}: shred: {e}"));
                    continue;
                }
            };
            let rin = to_recon(rm, &out);
            let back = match reconstruct(rm, &rin, out.id.as_deref()) {
                Ok(b) => b,
                Err(e) => {
                    failures.push(format!("{name}: reconstruct: {e}"));
                    continue;
                }
            };
            let mut diffs = Vec::new();
            sem_eq(&v, &back, "$", &mut diffs);
            if !diffs.is_empty() {
                diffs.truncate(3);
                failures.push(format!("{name}: {}", diffs.join(" | ")));
            }
        }
        eprintln!(
            "{sdir}: {count} corpus examples, {} failures",
            failures.len()
        );
        total += count;
        for f in failures.iter().take(40) {
            all_failures.push(format!("[{sdir}] {f}"));
        }
        if failures.len() > 40 {
            all_failures.push(format!("[{sdir}] … and {} more", failures.len() - 40));
        }
    }
    // A present-but-empty corpus directory is a fetch that did not happen,
    // not a round-trip failure. Say which, so the next person does not read
    // this as a data-fidelity bug.
    assert!(
        total > 1000,
        "{}",
        if total == 0 {
            "the corpus directory exists but holds no stu3/r4/r5 examples: \
             the fetch did not happen. Fetch it, or unset FHIR_POSTGRESQL_CORPUS_DIR \
             to skip this test."
                .to_string()
        } else {
            // A partial corpus is the dangerous case: it runs, it passes its
            // per-file checks, and it looks like coverage. The threshold is
            // what stops 150 examples from standing in for 4,000.
            format!(
                "ran only {total} examples, expected the full corpus (>1000). \
                 A partial corpus passes every file it does have and proves \
                 much less than it appears to."
            )
        }
    );
    assert!(
        all_failures.is_empty(),
        "round-trip failures:\n{}",
        all_failures.join("\n")
    );
    for (entry, hits) in KNOWN_BAD_ID.iter().zip(&bad_id_hits) {
        eprintln!("known-bad id {entry:?}: {hits} example(s)");
        assert!(
            *hits > 0,
            "KNOWN_BAD_ID entry {entry:?} matched nothing: the example is gone or fixed, so remove it"
        );
    }
    for (rule, hits) in KNOWN_INVALID.iter().zip(&rule_hits) {
        eprintln!("known-invalid {rule:?}: {hits} example(s)");
        assert!(
            *hits > 0,
            "KNOWN_INVALID rule {rule:?} matched nothing: the examples it excused are gone or fixed, so remove it"
        );
    }
}

/// JSON that breaks a rule, or that a typed column could change: none of it is
/// tied to the type of the element it replaces.
const HOSTILE: &[&str] = &[
    "null",
    "true",
    "-0",
    "-0.0",
    "1.0",
    "1E+2",
    "1e400",
    "0.10",
    "123456789012345678901",
    r#""""#,
    r#"" ""#,
    r#""a ""#,
    r#""\u0000""#,
    r#""\u001f""#,
    r#""\ufeffx""#,
    r#""e\u0301""#,
    r#""true""#,
    r#""-0""#,
    r#""+5""#,
    r#""2020-02""#,
    r#""2020-02-30""#,
    r#""2020-01-01T24:00:00Z""#,
    r#""2020-01-01T00:00:00+14:00""#,
    r#""2020-01-01T10:00:00.1234567890123Z""#,
    r#""2016-12-31T23:59:60Z""#,
    r#""Patient/1/_history/2""#,
    r#""Patient/""#,
    r##""#x""##,
    r#""http://example.org/Patient/1#f""#,
    "{}",
    "[]",
    "[null]",
    r#"["a","b"]"#,
    r#"{"id":"x"}"#,
    r#"[null,{"id":"x"}]"#,
    r#"{"extension":[{"url":"u","id":"i","valueInteger":-0}]}"#,
    r#"{"extension":[{"url":"u","_url":{"id":"q"},"valueInteger":1}]}"#,
    r#"{"modifierExtension":[{"url":"u","valueCode":"v"}]}"#,
];

/// A JSON Pointer to every value below the root.
fn pointers(v: &Value, at: &str, out: &mut Vec<String>) {
    let mut visit = |key: &str, child: &Value| {
        let p = format!("{at}/{key}");
        pointers(child, &p, out);
        out.push(p);
    };
    match v {
        Value::Object(m) => m.iter().for_each(|(k, c)| visit(k, c)),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .for_each(|(i, c)| visit(&i.to_string(), c)),
        _ => {}
    }
}

/// Drop the padding of parallel `name` / `_name` arrays, which a malformed
/// resource can get wrong and reconstruction puts right. It holds no content.
fn without_padding(v: &mut Value) {
    match v {
        Value::Object(m) => {
            let lanes: Vec<String> = m
                .keys()
                .filter_map(|k| k.strip_prefix('_'))
                .flat_map(|k| [k.to_string(), format!("_{k}")])
                .collect();
            for lane in lanes {
                if let Some(Value::Array(a)) = m.get_mut(&lane) {
                    while a.last().is_some_and(Value::is_null) {
                        a.pop();
                    }
                    if a.is_empty() {
                        m.remove(&lane);
                    }
                }
            }
            m.values_mut().for_each(without_padding);
        }
        Value::Array(a) => a.iter_mut().for_each(without_padding),
        _ => {}
    }
}

/// `db:R4.2`: whatever `shred` accepts comes back as it was given. The examples
/// hold only well-formed values, so they cannot show a value that is silently
/// changed; here one value of an example at a time is replaced by a hostile one,
/// or given a hostile `_name` beside it. A refusal is always right.
///
/// Shown to fail on `-0` with the check of **F-217** removed (`T11.10`).
#[test]
fn accepted_mutations_round_trip() {
    let (Some(corpus), Some(spec)) = (corpus_root(), spec_root()) else {
        assert!(!corpus_required(), "the corpus or the spec dir is missing");
        eprintln!("skipping: corpus or spec dir missing");
        return;
    };
    let hostile: Vec<Value> = HOSTILE
        .iter()
        .map(|s| serde_json::from_str(s).expect(s))
        .collect();
    // xorshift64 with a fixed seed: every run makes the same mutations.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut below = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % n as u64).expect("below n")
    };
    let (mut accepted, mut failures) = (0usize, Vec::new());
    for (cdir, sdir) in [("stu3", "r3"), ("r4", "r4"), ("r5", "r5")] {
        let nested = corpus.join(sdir).join("fhir-examples-json");
        let ex = if nested.exists() {
            nested
        } else {
            corpus.join(cdir)
        };
        let defs = spec.join(sdir).join("fhir-definitions-json");
        if !ex.exists() || !defs.exists() {
            assert!(!corpus_required(), "{sdir}: examples or definitions");
            continue;
        }
        let map = fhir_postgresql_gen::generate(&defs, sdir).expect("generate");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&ex)
            .expect("dir")
            .map(|f| f.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        // One example of each resource type.
        let mut seen = std::collections::BTreeSet::new();
        for file in files {
            let bytes = std::fs::read(&file).expect("read");
            let Ok(original) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let Some(rt) = original["resourceType"].as_str() else {
                continue;
            };
            let Some(rm) = map.resources.get(rt) else {
                continue;
            };
            if bytes.len() > 20_000 || shred(rm, &original).is_err() || !seen.insert(rt.to_string())
            {
                continue;
            }
            let mut places = Vec::new();
            pointers(&original, "", &mut places);
            places.retain(|p| p != "/resourceType");
            for _ in 0..200 {
                let place = &places[below(places.len())];
                let value = &hostile[below(hostile.len())];
                let mut v = original.clone();
                let (parent, key) = place.rsplit_once('/').expect("a pointer");
                match v.pointer_mut(parent) {
                    Some(Value::Object(m)) if !key.starts_with('_') && below(4) == 0 => {
                        m.insert(format!("_{key}"), value.clone());
                    }
                    _ => *v.pointer_mut(place).expect("a place") = value.clone(),
                }
                let Ok(out) = shred(rm, &v) else { continue };
                accepted += 1;
                let mut diffs = Vec::new();
                match reconstruct(rm, &to_recon(rm, &out), out.id.as_deref()) {
                    Ok(mut back) => {
                        without_padding(&mut v);
                        without_padding(&mut back);
                        sem_eq(&v, &back, "", &mut diffs);
                    }
                    Err(e) => diffs.push(e.to_string()),
                }
                if let Some(d) = diffs.first() {
                    failures.push(format!("{sdir} {rt} {place} = {value}: {d}"));
                }
            }
        }
    }
    assert!(accepted > 10_000, "only {accepted} mutations accepted");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
