//! What the generator refuses, and says it cannot compile, shown with small
//! invented definitions. The official packages are well formed, so they never
//! reach these branches (**F-212**).

use std::path::PathBuf;
use std::process::Command;

use fhir_postgresql_gen::{GenError, assets, generate};
use fhir_postgresql_map::RelMap;
use fhir_postgresql_map::model::{ElemKind, SearchDef, TargetKind};
use serde_json::{Value, json};

/// The files of one release's definitions.
#[derive(Clone)]
struct Defs {
    types: Vec<Value>,
    resources: Vec<Value>,
    params: Vec<Value>,
    value_sets: Vec<Value>,
}

fn structure(name: &str, kind: &str, elements: &[Value]) -> Value {
    let mut all = vec![json!({"path": name})];
    all.extend_from_slice(elements);
    json!({
        "resourceType": "StructureDefinition", "name": name, "kind": kind,
        "fhirVersion": "5.0.0", "snapshot": {"element": all}
    })
}

fn element(path: &str, types: &[&str], max: &str) -> Value {
    let types: Vec<Value> = types.iter().map(|t| json!({"code": t})).collect();
    json!({"path": path, "max": max, "type": types})
}

/// `n` string elements below `path`.
fn strings(path: &str, n: usize) -> Vec<Value> {
    (0..n)
        .map(|i| element(&format!("{path}.s{i}"), &["string"], "1"))
        .collect()
}

fn content_ref(path: &str, target: &str) -> Value {
    json!({"path": path, "max": "*", "contentReference": target})
}

fn bound(path: &str, value_set: &str) -> Value {
    let mut e = element(path, &["code"], "1");
    e["binding"] = json!({"strength": "required", "valueSet": value_set});
    e
}

impl Defs {
    /// A resource `T` with these elements, beside a few datatypes.
    fn new(elements: &[Value]) -> Self {
        let mut types: Vec<Value> = [
            "boolean", "code", "dateTime", "decimal", "integer", "string", "uri",
        ]
        .iter()
        .map(
            |t| json!({"resourceType": "StructureDefinition", "name": t, "kind": "primitive-type"}),
        )
        .collect();
        for (name, elements) in [
            (
                "Name",
                vec![
                    element("Name.text", &["string"], "1"),
                    element("Name.given", &["string"], "*"),
                ],
            ),
            (
                "Period",
                vec![
                    element("Period.start", &["dateTime"], "1"),
                    element("Period.end", &["dateTime"], "1"),
                ],
            ),
            (
                "Quantity",
                vec![
                    element("Quantity.value", &["decimal"], "1"),
                    element("Quantity.currency", &["code"], "1"),
                ],
            ),
            (
                "Reference",
                vec![element("Reference.reference", &["string"], "1")],
            ),
            (
                "CodeableReference",
                vec![element("CodeableReference.reference", &["Reference"], "1")],
            ),
            // A `code` that is no code.
            (
                "Odd",
                vec![
                    element("Odd.system", &["uri"], "1"),
                    element("Odd.code", &["Name"], "1"),
                ],
            ),
            // Too wide to flatten alone; the two halves are so together.
            ("Wide", strings("Wide", 151)),
            ("Left", strings("Left", 80)),
            ("Right", strings("Right", 80)),
        ] {
            types.push(structure(name, "complex-type", &elements));
        }
        Self {
            types,
            resources: vec![structure("T", "resource", elements)],
            params: Vec::new(),
            value_sets: Vec::new(),
        }
    }

    fn write(&self, dir: &std::path::Path) {
        std::fs::create_dir_all(dir).expect("scratch dir");
        for (file, resources) in [
            ("profiles-types.json", &self.types),
            ("profiles-resources.json", &self.resources),
            ("search-parameters.json", &self.params),
            ("valuesets.json", &self.value_sets),
        ] {
            let entry: Vec<Value> = resources.iter().map(|r| json!({"resource": r})).collect();
            let bundle = json!({"resourceType": "Bundle", "entry": entry});
            std::fs::write(dir.join(file), bundle.to_string()).expect("write definitions");
        }
    }

    fn generate(&self, name: &str) -> Result<RelMap, GenError> {
        let dir = scratch(name);
        self.write(&dir);
        let map = generate(&dir, "r5");
        std::fs::remove_dir_all(&dir).expect("remove scratch dir");
        map
    }
}

/// A directory of this test's own under the workspace's `target/`.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-scratch")
        .join(format!("gen-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn unusable_definitions_are_refused_by_name() {
    let twice = |t: &str| element("T.x", &[t], "*");
    let wide = strings("T", 1501);
    // Each holds the other, once: a resource without an end, and no table for its rows.
    let holds = |path: &str, target: &str| {
        let mut e = content_ref(path, target);
        e["max"] = json!("1");
        e
    };
    for (name, elements, says) in [
        (
            "two-types",
            vec![element("T.x", &["string", "code"], "1")],
            "T.x: expected exactly one type",
        ),
        (
            "no-type",
            vec![element("T.x", &[], "1")],
            "T.x: expected exactly one type",
        ),
        (
            "repeating-choice",
            vec![element("T.x[x]", &["string", "code"], "*")],
            "T.x[x]: repeating choice",
        ),
        (
            "empty-choice",
            vec![element("T.x[x]", &[], "1")],
            "T.x[x]: choice without types",
        ),
        (
            "repeating-resource",
            vec![twice("Resource")],
            "T.x: repeating inline Resource",
        ),
        (
            "unknown-type",
            vec![twice("Nope")],
            "T.x: unknown type \"Nope\"",
        ),
        (
            "three-lanes",
            vec![
                element("T.item", &["BackboneElement"], "*"),
                content_ref("T.item.a", "#T.item"),
                content_ref("T.item.b", "#T.item"),
                content_ref("T.item.c", "#T.item"),
            ],
            "T.item.c: more than two cyclic referrers for T.item",
        ),
        (
            "each-holds-the-other",
            vec![
                element("T.a", &["BackboneElement"], "1"),
                holds("T.a.b", "#T.b"),
                element("T.b", &["BackboneElement"], "1"),
                holds("T.b.a", "#T.a"),
            ],
            "T.b.a: cyclic contentReference to a flattened element T.a",
        ),
        ("too-wide", wide, "table t has 1501 columns"),
    ] {
        let e = Defs::new(&elements)
            .generate(name)
            .expect_err(name)
            .to_string();
        assert!(e.starts_with("build: ") && e.contains(says), "{name}: {e}");
    }
}

#[test]
fn incomplete_packages_are_refused() {
    let whole = Defs::new(&[element("T.x", &["string"], "1")]);
    let refusal = |defs: &Defs, name: &str| defs.generate(name).expect_err(name).to_string();

    let mut none = whole.clone();
    none.resources = vec![json!({"resourceType": "CapabilityStatement"})];
    assert_eq!(
        refusal(&none, "no-resources"),
        "spec: no resource definitions found"
    );

    let mut bare = whole.clone();
    bare.types.push(json!({
        "resourceType": "StructureDefinition", "name": "Bare", "kind": "complex-type"
    }));
    assert_eq!(refusal(&bare, "no-snapshot"), "spec: Bare: no snapshot");

    // Entries of other kinds are passed over, in both files.
    let mut mixed = whole.clone();
    for list in [&mut mixed.types, &mut mixed.resources] {
        list.push(json!({"resourceType": "CapabilityStatement"}));
        list.push(json!({"resourceType": "StructureDefinition", "name": "L", "kind": "logical"}));
    }
    let map = mixed.generate("mixed").expect("generate");
    assert_eq!(map.resources.keys().collect::<Vec<_>>(), ["T"]);

    let absent = generate(&scratch("absent"), "r5")
        .expect_err("absent")
        .to_string();
    assert!(absent.contains("profiles-types.json"), "{absent}");
}

/// Everything too wide to flatten gets a table of its own, however it is
/// reached (`G2.6a`).
#[test]
fn a_wide_element_owns_its_table_however_it_is_reached() {
    let mut elements = vec![
        element("T.block", &["BackboneElement"], "1"),
        element("T.typed", &["Wide"], "1"),
        element("T.pick[x]", &["Left", "Right"], "1"),
        json!({"path": "T.again", "max": "1", "contentReference": "#T.block"}),
        element("T.narrow", &["Period"], "1"),
    ];
    elements.extend(strings("T.block", 151));
    let map = Defs::new(&elements).generate("wide").expect("generate");
    let rm = &map.resources["T"];
    for e in &rm.node(rm.root).elems {
        assert_eq!(e.table.is_some(), e.json != "narrow", "{}", e.json);
    }
}

/// A value set is enforced whole or not at all (`M3.7`): a part that cannot be
/// enumerated must not turn into a refusal of valid codes.
#[test]
fn a_value_set_that_cannot_be_enumerated_is_not_enforced() {
    let system = |url: &str| json!({"system": url});
    let set = |include: Value, exclude: Value| json!({"include": include, "exclude": exclude});
    let listed = json!({"system": "urn:s", "concept": [{"code": "a"}, {"code": "b"}]});
    let cases = [
        (
            "listed",
            set(json!([listed]), json!([])),
            Some(vec!["a", "b"]),
        ),
        (
            "whole-system",
            set(json!([system("urn:whole")]), json!([])),
            Some(vec!["k", "l"]),
        ),
        (
            "minus-one",
            set(
                json!([listed]),
                json!([{"system": "urn:s", "concept": [{"code": "a"}]}]),
            ),
            Some(vec!["b"]),
        ),
        (
            "minus-other",
            set(
                json!([listed]),
                json!([{"system": "urn:t", "concept": [{"code": "a"}]}]),
            ),
            Some(vec!["a", "b"]),
        ),
        (
            "nested",
            set(json!([{"valueSet": ["urn:vs:listed"]}]), json!([])),
            Some(vec!["a", "b"]),
        ),
        (
            "filter",
            set(json!([{"system": "urn:s", "filter": []}]), json!([])),
            None,
        ),
        (
            "part-system",
            set(json!([system("urn:part")]), json!([])),
            None,
        ),
        (
            "no-system",
            set(json!([system("urn:unknown")]), json!([])),
            None,
        ),
        (
            "empty-system",
            set(json!([system("urn:empty")]), json!([])),
            None,
        ),
        ("neither", set(json!([{}]), json!([])), None),
        (
            "both",
            set(
                json!([{"system": "urn:s", "valueSet": ["urn:vs:listed"]}]),
                json!([]),
            ),
            None,
        ),
        (
            "itself",
            set(json!([{"valueSet": ["urn:vs:itself"]}]), json!([])),
            None,
        ),
        (
            "codeless",
            set(json!([{"system": "urn:s", "concept": [{}]}]), json!([])),
            None,
        ),
        (
            "minus-filter",
            set(json!([listed]), json!([{"system": "urn:s", "filter": []}])),
            None,
        ),
        (
            "minus-system",
            set(json!([listed]), json!([{"system": "urn:s"}])),
            None,
        ),
        (
            "minus-all",
            set(
                json!([listed]),
                json!([{"system": "urn:s", "concept": [{"code": "a"}, {"code": "b"}]}]),
            ),
            None,
        ),
    ];
    let mut elements: Vec<Value> = cases
        .iter()
        .map(|(name, ..)| bound(&format!("T.{name}"), &format!("urn:vs:{name}|5.0.0")))
        .collect();
    // Not in the release at all; and a type that carries no code.
    elements.push(bound("T.missing", "urn:vs:missing"));
    let mut text = element("T.text", &["string"], "1");
    text["binding"] = json!({"strength": "required", "valueSet": "urn:vs:listed"});
    elements.push(text);

    let mut defs = Defs::new(&elements);
    defs.value_sets = cases
        .iter()
        .map(|(name, compose, _)| {
            json!({"resourceType": "ValueSet", "url": format!("urn:vs:{name}"), "compose": compose})
        })
        .collect();
    defs.value_sets.extend([
        json!({"resourceType": "ValueSet"}),
        json!({"resourceType": "ConceptMap", "url": "urn:map"}),
        json!({"resourceType": "CodeSystem", "url": "urn:whole", "content": "complete",
               "concept": [{"code": "k", "concept": [{"code": "l"}]}]}),
        json!({"resourceType": "CodeSystem", "url": "urn:part", "content": "fragment",
               "concept": [{"code": "k"}]}),
        json!({"resourceType": "CodeSystem", "url": "urn:empty", "content": "complete",
               "concept": []}),
    ]);
    let map = defs.generate("value-sets").expect("generate");
    let rm = &map.resources["T"];
    let codes = |name: &str| {
        let elems = &rm.node(rm.root).elems;
        let e = elems.iter().find(|e| e.json == name).expect(name);
        e.binding.as_ref().map(|b| {
            let set = &rm.value_sets[usize::try_from(b.set).expect("index")];
            set.codes.values().flatten().cloned().collect::<Vec<_>>()
        })
    };
    for (name, _, want) in cases {
        let want = want.map(|w| w.into_iter().map(str::to_string).collect::<Vec<_>>());
        assert_eq!(codes(name), want, "{name}");
    }
    assert_eq!(codes("missing"), None);
    assert_eq!(codes("text"), None, "a string is not bound");
}

/// A parameter that cannot be compiled says why, and never compiles to
/// something wider than it asked for (`C0.11`).
#[test]
fn a_search_parameter_compiles_or_says_why_not() {
    let mut defs = Defs::new(&[
        element("T.status", &["code"], "1"),
        element("T.flag", &["boolean"], "1"),
        element("T.name", &["Name"], "1"),
        element("T.period", &["Period"], "1"),
        element("T.title", &["string"], "1"),
        element("T.alias", &["string"], "*"),
        element("T.ref", &["Reference"], "1"),
        element("T.about", &["CodeableReference"], "1"),
        element("T.value[x]", &["string", "Quantity"], "1"),
        element("T.big[x]", &["Left", "Right", "string"], "1"),
        element("T.odd", &["Odd"], "1"),
    ]);
    let cases = [
        ("composite", "T.status", Err("not compiled")),
        ("odd", "T.status", Err("not compiled")),
        ("token", "T.status", Ok(1)),
        ("token", "(T.status as code)", Ok(1)),
        ("token", "(T.status)", Ok(1)),
        (
            "token",
            "T.status.exists()",
            Err("exists() is only compiled for a boolean choice"),
        ),
        ("token", "T.status | T.nope", Err("no element \"nope\"")),
        ("token", "Other.status", Err("does not start at T")),
        ("token", "T", Err("empty path")),
        ("token", "T.nope", Err("no element \"nope\"")),
        (
            "token",
            "T.extension('urn:x').value",
            Err("extension() paths"),
        ),
        (
            "token",
            "T.ofType(string)",
            Err("cast with no preceding element"),
        ),
        (
            "token",
            "T.status.lower()",
            Err("unsupported function segment"),
        ),
        (
            "token",
            "T.status.more",
            Err("cannot navigate into \"status\""),
        ),
        ("token", "T.value.more", Err("navigated without ofType()")),
        (
            "token",
            "T.value.ofType(uri)",
            Err("no choice variant \"valueUri\""),
        ),
        ("token", "T.name", Err("name")),
        ("token", "T.odd", Err("no token shape")),
        ("string", "T.name", Ok(2)),
        ("string", " title | alias ", Ok(2)),
        ("string", "alias | title | alias", Ok(2)),
        ("string", "title | missing", Err("does not start at T")),
        ("string", "title | period", Err("no string parts")),
        ("string", "period | title", Err("no string parts")),
        ("string", "T.value", Ok(1)),
        ("string", "T.big.ofType(string)", Ok(1)),
        ("string", "T.period", Err("no string parts")),
        ("quantity", "T.value", Ok(1)),
        ("quantity", "T.name", Err("no quantity shape")),
        (
            "quantity",
            "T.status",
            Err("cannot compile Quantity parameter here"),
        ),
        ("date", "T.period", Ok(1)),
        ("date", "period", Ok(1)),
        ("date", "period | missing", Err("does not start at T")),
        ("date", "Other.period", Err("does not start at T")),
        ("date", "period.first()", Err("does not start at T")),
        (
            "date",
            "(start | period.start).first()",
            Err("does not start at T"),
        ),
        ("date", "T.name", Err("no date shape")),
        ("date", "T.flag", Err("without a sort column")),
        ("number", "T.flag", Err("non-numeric")),
        ("reference", "T.ref", Ok(1)),
        ("reference", "T.about", Ok(1)),
        ("reference", "T.ref.reference", Ok(1)),
        ("reference", "T.name", Err("no reference shape")),
        ("date", "T.value", Err("no compilable choice variant")),
        ("uri", "T.name", Err("cannot compile Uri on complex")),
    ];
    for (i, (ty, expression, _)) in cases.iter().enumerate() {
        defs.params.push(json!({
            "resourceType": "SearchParameter", "code": format!("p{i:02}"), "type": ty,
            "base": ["T"], "expression": expression
        }));
    }
    defs.params.push(json!({
        "resourceType": "SearchParameter", "code": "silent", "type": "token", "base": ["T"]
    }));
    let map = defs.generate("search").expect("generate");
    let find = |code: &str| -> &SearchDef {
        let all = &map.resources["T"].search;
        all.iter().find(|d| d.code == code).expect("a definition")
    };
    for (i, (ty, expression, want)) in cases.iter().enumerate() {
        let def = find(&format!("p{i:02}"));
        let note = def.note.as_deref().unwrap_or_default();
        match want {
            Ok(n) => assert_eq!(def.targets.len(), *n, "{ty} {expression}: {note}"),
            Err(says) => {
                assert!(
                    def.targets.is_empty(),
                    "{ty} {expression}: {:?}",
                    def.targets
                );
                assert!(note.contains(says), "{ty} {expression}: {note}");
            }
        }
    }
    assert_eq!(find("silent").note.as_deref(), Some("no expression"));

    // A variant in a table of its own is searched there, not in the base table.
    let rm = &map.resources["T"];
    let big = rm
        .node(rm.root)
        .elems
        .iter()
        .find(|e| e.json == "big")
        .expect("big");
    assert!(matches!(big.kind, ElemKind::Choice(_)));
    let at = cases
        .iter()
        .position(|c| c.1 == "T.big.ofType(string)")
        .expect("case");
    let target = &find(&format!("p{at:02}")).targets[0];
    assert_eq!(Some(target.table), big.table);
    assert!(matches!(target.kind, TargetKind::Str { .. }));
}

/// A second pass finds the folded columns of the first and adds none.
#[test]
fn folded_columns_are_added_once() {
    let mut defs = Defs::new(&[element("T.x", &["string"], "1")]);
    defs.params.push(json!({
        "resourceType": "SearchParameter", "code": "x", "type": "string",
        "base": ["T"], "expression": "T.x"
    }));
    let map = defs.generate("folded").expect("generate");
    let json = |map: &RelMap| serde_json::to_value(map).expect("JSON");

    let mut again = map.clone();
    let rm = again.resources.get_mut("T").expect("T");
    let target = &mut rm.search[0].targets[0];
    let TargetKind::Str { norm, .. } = &mut target.kind else {
        panic!("{target:?}")
    };
    assert!(norm.take().is_some());
    assert_ne!(json(&again), json(&map));
    fhir_postgresql_gen::search::add_norm_columns(&mut again);
    assert_eq!(json(&again), json(&map));
}

/// `regen-assets --check` with invented definitions: every asset differs, the
/// exit status says so, and nothing is written.
#[test]
fn the_asset_check_fails_on_drift_and_writes_nothing() {
    let check = |root: &std::path::Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_regen-assets"))
            .arg("--check")
            .env(assets::ENV_SPEC_DIR, root)
            .output()
            .expect("run regen-assets");
        let text = [out.stdout, out.stderr].concat();
        (out.status.code(), String::from_utf8(text).expect("utf-8"))
    };
    let sums = assets::assets_root().join("CHECKSUMS.txt");
    let before = std::fs::read(&sums).expect("CHECKSUMS.txt");

    let root = scratch("regen");
    let defs = Defs::new(&[element("T.x", &["string"], "1")]);
    for version in ["r3", "r4", "r5"] {
        defs.write(&root.join(version).join("fhir-definitions-json"));
    }
    let (code, text) = check(&root);
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(text.matches("DRIFTED").count(), 3, "{text}");
    assert!(text.contains("3 asset(s) differ"), "{text}");

    // One release missing is an error, not three assets that agree.
    std::fs::remove_dir_all(root.join("r4")).expect("remove r4");
    let (code, text) = check(&root);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("regen-assets: "), "{text}");

    // A directory that is not there is named. No other one is used instead.
    let (code, text) = check(&root.join("mistyped"));
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("mistyped"), "{text}");

    std::fs::remove_dir_all(&root).expect("remove scratch dir");
    assert_eq!(std::fs::read(&sums).expect("CHECKSUMS.txt"), before);
}

/// Finding 12: a parameter that found only part of its elements would leave
/// matches out without saying so, so it is refused whole (`P6.1`). The parts
/// that may be left out are those no value of the parameter's type can match.
#[test]
fn no_bundled_parameter_searches_only_part_of_its_elements() {
    let benign = [
        "path does not start at ",
        "no choice variant ",
        "no quantity shape in \"valueSampledData\"",
    ];
    for version in fhir_postgresql_map::model::RelMap::bundled_versions() {
        let map = fhir_postgresql_map::model::RelMap::bundled(version).expect("bundled map");
        for (name, rm) in &map.resources {
            for def in rm.search.iter().filter(|d| !d.targets.is_empty()) {
                for note in def.note.iter().flat_map(|n| n.split("; ")) {
                    assert!(
                        benign.iter().any(|b| note.contains(b)),
                        "{version} {name}.{}: {note}",
                        def.code
                    );
                }
            }
        }
        for (name, code) in [("Observation", "date"), ("Condition", "onset-age")] {
            let def = map.resources[name].search.iter().find(|d| d.code == code);
            assert!(
                def.is_some_and(|d| !d.targets.is_empty()),
                "{version} {code}"
            );
        }
    }
}
