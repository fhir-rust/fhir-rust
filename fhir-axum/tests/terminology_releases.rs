//! Wire-contract coverage of the SNOMED CT® terminology routes (`SV2.20`)
//! across mounted R3, R4, and R5 releases.
//!
//! Runs in its own integration test binary so the process-global `STORES` and
//! `TERMINOLOGY` `OnceLock`s mount `/r3`, `/r4`, and `/r5` together with a
//! synthetic RF2 Snapshot carrying an active `TEXT_DEFINITION` row, leaving
//! `--test main`'s unmounted `/r4` checks untouched.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use fhir::validate::Validate as _;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use serde_json::Value;
use snomed::core::constants::{IS_A, TEXT_DEFINITION};
use snomed::core::sctid::{ComponentType, SctId};
use tokio::sync::OnceCell;
use tower::ServiceExt;

const VERSION: &str = "http://snomed.info/sct/900000000000207008/version/20190731";
const ROOT: &str = "138875005";
const FINDING: &str = "404684003";
const DISEASE: &str = "64572001";
const SYSTEM: &str = "http://snomed.info/sct";
const DEFINITION: &str = "Observations or judgments regarding a patient.";

struct Harness {
    router: Router,
    token: String,
    _scratch: PathBuf,
}

fn write_rf2(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write fixture");
}

fn write_release(root: &Path) {
    let module = "900000000000207008";
    write_rf2(
        root,
        "Snapshot/Terminology/sct2_Concept_Snapshot_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tdefinitionStatusId\n\
             {ROOT}\t20190731\t1\t{module}\t900000000000074008\n\
             {FINDING}\t20190731\t1\t{module}\t900000000000074008\n\
             {DISEASE}\t20190731\t1\t{module}\t900000000000074008\n"
        ),
    );
    let desc = |item: u64| SctId::compose(item, ComponentType::Description, None).unwrap();
    let fsn = "900000000000003001";
    let synonym = "900000000000013009";
    let def_type = TEXT_DEFINITION.to_string();
    let cs = "900000000000448009";
    write_rf2(
        root,
        "Snapshot/Terminology/sct2_Description_Snapshot-en_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tconceptId\tlanguageCode\ttypeId\tterm\tcaseSignificanceId\n\
             {}\t20190731\t1\t{module}\t{ROOT}\ten\t{fsn}\tSNOMED CT Concept (SNOMED RT+CTV3)\t{cs}\n\
             {}\t20190731\t1\t{module}\t{FINDING}\ten\t{fsn}\tClinical finding (finding)\t{cs}\n\
             {}\t20190731\t1\t{module}\t{FINDING}\ten\t{synonym}\tClinical finding\t{cs}\n\
             {}\t20190731\t1\t{module}\t{DISEASE}\ten\t{fsn}\tDisease (disorder)\t{cs}\n",
            desc(1001),
            desc(1002),
            desc(1004),
            desc(1003),
        ),
    );
    write_rf2(
        root,
        "Snapshot/Terminology/sct2_TextDefinition_Snapshot-en_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tconceptId\tlanguageCode\ttypeId\tterm\tcaseSignificanceId\n\
             {}\t20190731\t1\t{module}\t{FINDING}\ten\t{def_type}\t{DEFINITION}\t{cs}\n",
            desc(1005),
        ),
    );
    write_rf2(
        root,
        "Snapshot/Refset/Language/der2_cRefset_LanguageSnapshot-en_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\trefsetId\treferencedComponentId\tacceptabilityId\n\
             80000000-0000-4000-8000-000000000001\t20190731\t1\t{module}\t900000000000509007\t{}\t900000000000548007\n\
             80000000-0000-4000-8000-000000000002\t20190731\t1\t{module}\t900000000000509007\t{}\t900000000000548007\n",
            desc(1004),
            desc(1005),
        ),
    );
    let rel = |item: u64| SctId::compose(item, ComponentType::Relationship, None).unwrap();
    let inferred = "900000000000011006";
    write_rf2(
        root,
        "Snapshot/Terminology/sct2_Relationship_Snapshot_INT_20190731.txt",
        &format!(
            "id\teffectiveTime\tactive\tmoduleId\tsourceId\tdestinationId\trelationshipGroup\ttypeId\tcharacteristicTypeId\tmodifierId\n\
             {}\t20190731\t1\t{module}\t{FINDING}\t{ROOT}\t0\t{IS_A}\t{inferred}\t900000000000451002\n\
             {}\t20190731\t1\t{module}\t{DISEASE}\t{FINDING}\t0\t{IS_A}\t{inferred}\t900000000000451002\n",
            rel(1001),
            rel(1002),
        ),
    );
}

async fn harness() -> &'static Harness {
    static READY: OnceCell<Harness> = OnceCell::const_new();
    READY
        .get_or_init(|| async {
            use pasetors::claims::Claims;
            use pasetors::keys::Generate;

            let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
                .expect("kp");
            let mut claims = Claims::new().expect("claims");
            claims.subject("terminology-tester").expect("subject");
            let token = pasetors::version4::PublicToken::sign(
                &kp.secret,
                &claims.to_string().expect("claims json"),
                None,
                None,
            )
            .expect("sign token");

            let scratch = std::env::temp_dir()
                .join(format!("fhir-axum-term-releases-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&scratch);
            let assets_dir = scratch.join("assets");
            let rf2_dir = scratch.join("rf2");
            let export_dir = scratch.join("exports");
            std::fs::create_dir_all(&assets_dir).expect("assets dir");
            let db = scratch.join("fhir.sqlite");

            let src_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
            for version in ["r3", "r4", "r5"] {
                let bytes =
                    std::fs::read(src_assets.join(format!("fhir-sqlite-relmap-{version}.json.gz")))
                        .expect("read relmap");
                let mut map = RelMap::from_gz_bytes(&bytes).expect("decode relmap");
                map.resources
                    .retain(|name, _| matches!(name.as_str(), "CodeSystem" | "ValueSet"));
                let narrowed_gz = map.to_gz_bytes().expect("encode narrowed");
                std::fs::write(
                    assets_dir.join(format!("fhir-sqlite-relmap-{version}.json.gz")),
                    narrowed_gz,
                )
                .expect("write narrowed");

                let store = SqliteStore::open(&db, Arc::new(map)).await.expect("open");
                store.init(&format!("term-{version}")).await.expect("init");
            }

            std::env::set_var(
                fhir_axum::auth::ENV_PUBLIC_KEY,
                hex::encode(kp.public.as_bytes()),
            );
            std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
            std::env::set_var("FHIR_AXUM_DB", &db);
            std::env::set_var("FHIR_AXUM_ASSETS", &assets_dir);
            std::env::set_var("FHIR_AXUM_EXPORT_DIR", &export_dir);
            std::env::remove_var(fhir_axum::terminology::ENV_RF2);

            write_release(&rf2_dir);
            let language = SctId::parse("900000000000509007").ok();
            let release =
                fhir_axum::terminology::load(&rf2_dir, Some(VERSION.to_string()), language)
                    .expect("load rf2");
            fhir_axum::terminology::install(release).expect("install terminology once");

            let (_ctx, router) = fhir_axum::app::boot(Environment::Test)
                .await
                .expect("boot multi-release app");
            let versions = fhir_axum::store::versions().expect("mounted");
            assert_eq!(versions.mounted(), vec!["r3", "r4", "r5"]);

            Harness {
                router,
                token,
                _scratch: scratch,
            }
        })
        .await
}

async fn get(h: &Harness, path: &str, pairs: &[(&str, &str)]) -> (u16, Value) {
    let uri = if pairs.is_empty() {
        path.to_string()
    } else {
        format!(
            "{path}?{}",
            serde_urlencoded::to_string(pairs).expect("encode query")
        )
    };
    let res = h
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(&uri)
                .header(header::AUTHORIZATION, format!("Bearer {}", h.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("oneshot");
    assert_eq!(
        res.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/fhir+json"),
        "{uri}"
    );
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).expect("json body"))
}

fn parameter<'a>(body: &'a Value, name: &str) -> Vec<&'a Value> {
    body["parameter"]
        .as_array()
        .expect("Parameters.parameter")
        .iter()
        .filter(|p| p["name"] == name)
        .collect()
}

macro_rules! check_valid {
    ($release:ident, $ty:ident, $body:expr) => {{
        let parsed: fhir::$release::resources::$ty = serde_json::from_value($body.clone())
            .unwrap_or_else(|e| {
                panic!(
                    "failed to deserialize as {}::{}: {e}\n{}",
                    stringify!($release),
                    stringify!($ty),
                    $body
                )
            });
        let issues = parsed.validate();
        assert!(
            issues.is_empty(),
            "{}::{} validation failed: {issues:?}\n{}",
            stringify!($release),
            stringify!($ty),
            $body
        );
    }};
}

#[tokio::test]
async fn r3_r4_r5_metadata_declares_terminology_operations_valid_in_each_release() {
    let h = harness().await;
    for version in ["r3", "r4", "r5"] {
        let (status, body) = get(h, &format!("/{version}/metadata"), &[]).await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{version}: {body}");
        match version {
            "r3" => {
                check_valid!(r3, CapabilityStatement, body);
                let rest_ops: Vec<&str> = body["rest"][0]["operation"]
                    .as_array()
                    .expect("r3 rest.operation")
                    .iter()
                    .filter_map(|o| o["name"].as_str())
                    .collect();
                assert!(rest_ops.contains(&"lookup"), "{rest_ops:?}");
                assert!(rest_ops.contains(&"subsumes"), "{rest_ops:?}");
                assert!(rest_ops.contains(&"expand"), "{rest_ops:?}");
            }
            "r4" | "r5" => {
                if version == "r4" {
                    check_valid!(r4, CapabilityStatement, body);
                } else {
                    check_valid!(r5, CapabilityStatement, body);
                }
                let resources = body["rest"][0]["resource"].as_array().expect("resources");
                let ops_of = |rtype: &str| -> Vec<&str> {
                    resources
                        .iter()
                        .find(|r| r["type"] == rtype)
                        .and_then(|r| r["operation"].as_array())
                        .expect("resource operation")
                        .iter()
                        .filter_map(|o| o["name"].as_str())
                        .collect()
                };
                assert_eq!(ops_of("CodeSystem"), vec!["lookup", "subsumes"]);
                assert_eq!(ops_of("ValueSet"), vec!["expand"]);
            }
            _ => unreachable!(),
        }
    }
}

async fn assert_lookup_contract(version: &str, expect_definition: bool) -> Value {
    let h = harness().await;
    let (status, body) = get(
        h,
        &format!("/{version}/CodeSystem/$lookup"),
        &[
            ("system", SYSTEM),
            ("code", FINDING),
            ("property", "parent"),
            ("property", "inactive"),
        ],
    )
    .await;
    assert_eq!(status, 200, "{version}: {body}");
    assert_eq!(parameter(&body, "name")[0]["valueString"], "SNOMED CT");
    assert_eq!(parameter(&body, "version")[0]["valueString"], VERSION);
    assert_eq!(
        parameter(&body, "display")[0]["valueString"],
        "Clinical finding"
    );
    let defs = parameter(&body, "definition");
    if expect_definition {
        assert_eq!(defs.len(), 1, "{version}: expected definition parameter");
        assert_eq!(defs[0]["valueString"], DEFINITION);
    } else {
        assert!(
            defs.is_empty(),
            "{version}: definition must be omitted before R5, got {defs:?}"
        );
    }
    body
}

async fn assert_lookup_refusals(version: &str) -> (Value, Value) {
    let h = harness().await;
    let (s404, b404) = get(
        h,
        &format!("/{version}/CodeSystem/$lookup"),
        &[
            ("system", SYSTEM),
            ("code", FINDING),
            (
                "version",
                "http://snomed.info/sct/900000000000207008/version/20200131",
            ),
        ],
    )
    .await;
    assert_eq!(s404, 404, "{b404}");
    assert_eq!(b404["issue"][0]["code"], "not-found");

    let (s400, b400) = get(
        h,
        &format!("/{version}/CodeSystem/$lookup"),
        &[
            ("system", SYSTEM),
            ("code", FINDING),
            ("displayLanguage", "en"),
        ],
    )
    .await;
    assert_eq!(s400, 400, "{b400}");
    assert_eq!(b400["issue"][0]["code"], "not-supported");
    (b404, b400)
}

#[tokio::test]
async fn r3_lookup_omits_definition_and_validates() {
    let body = assert_lookup_contract("r3", false).await;
    check_valid!(r3, Parameters, body);
    let (b404, b400) = assert_lookup_refusals("r3").await;
    check_valid!(r3, OperationOutcome, b404);
    check_valid!(r3, OperationOutcome, b400);
}

#[tokio::test]
async fn r4_lookup_omits_definition_and_validates() {
    let body = assert_lookup_contract("r4", false).await;
    check_valid!(r4, Parameters, body);
    let (b404, b400) = assert_lookup_refusals("r4").await;
    check_valid!(r4, OperationOutcome, b404);
    check_valid!(r4, OperationOutcome, b400);
}

#[tokio::test]
async fn r5_lookup_returns_definition_and_validates() {
    let body = assert_lookup_contract("r5", true).await;
    check_valid!(r5, Parameters, body);
    let (b404, b400) = assert_lookup_refusals("r5").await;
    check_valid!(r5, OperationOutcome, b404);
    check_valid!(r5, OperationOutcome, b400);
}

async fn assert_subsumes_contract(version: &str) -> (Value, Value, Value, Value) {
    let h = harness().await;
    let (s1, b1) = get(
        h,
        &format!("/{version}/CodeSystem/$subsumes"),
        &[("system", SYSTEM), ("codeA", ROOT), ("codeB", DISEASE)],
    )
    .await;
    assert_eq!(s1, 200, "{b1}");
    assert_eq!(parameter(&b1, "outcome")[0]["valueCode"], "subsumes");

    let (s2, b2) = get(
        h,
        &format!("/{version}/CodeSystem/$subsumes"),
        &[("system", SYSTEM), ("codeA", DISEASE), ("codeB", ROOT)],
    )
    .await;
    assert_eq!(s2, 200, "{b2}");
    assert_eq!(parameter(&b2, "outcome")[0]["valueCode"], "subsumed-by");

    let (s404, b404) = get(
        h,
        &format!("/{version}/CodeSystem/$subsumes"),
        &[
            ("system", SYSTEM),
            ("codeA", ROOT),
            ("codeB", DISEASE),
            (
                "version",
                "http://snomed.info/sct/900000000000207008/version/20200131",
            ),
        ],
    )
    .await;
    assert_eq!(s404, 404, "{b404}");
    assert_eq!(b404["issue"][0]["code"], "not-found");

    let (s400, b400) = get(
        h,
        &format!("/{version}/CodeSystem/$subsumes"),
        &[
            ("system", SYSTEM),
            ("codeA", ROOT),
            ("codeB", DISEASE),
            ("extra", "1"),
        ],
    )
    .await;
    assert_eq!(s400, 400, "{b400}");
    assert_eq!(b400["issue"][0]["code"], "not-supported");
    (b1, b2, b404, b400)
}

#[tokio::test]
async fn r3_subsumes_checks_direction_and_refusals() {
    let (b1, b2, b404, b400) = assert_subsumes_contract("r3").await;
    check_valid!(r3, Parameters, b1);
    check_valid!(r3, Parameters, b2);
    check_valid!(r3, OperationOutcome, b404);
    check_valid!(r3, OperationOutcome, b400);
}

#[tokio::test]
async fn r4_subsumes_checks_direction_and_refusals() {
    let (b1, b2, b404, b400) = assert_subsumes_contract("r4").await;
    check_valid!(r4, Parameters, b1);
    check_valid!(r4, Parameters, b2);
    check_valid!(r4, OperationOutcome, b404);
    check_valid!(r4, OperationOutcome, b400);
}

#[tokio::test]
async fn r5_subsumes_checks_direction_and_refusals() {
    let (b1, b2, b404, b400) = assert_subsumes_contract("r5").await;
    check_valid!(r5, Parameters, b1);
    check_valid!(r5, Parameters, b2);
    check_valid!(r5, OperationOutcome, b404);
    check_valid!(r5, OperationOutcome, b400);
}

async fn assert_expand_contract(version: &str) -> (Value, Value, Value, Value) {
    let h = harness().await;
    let isa = format!("{SYSTEM}?fhir_vs=isa/{FINDING}");
    let (s1, b1) = get(h, &format!("/{version}/ValueSet/$expand"), &[("url", &isa)]).await;
    assert_eq!(s1, 200, "{b1}");
    assert!(
        b1["expansion"]["identifier"]
            .as_str()
            .is_some_and(|s| s.starts_with("urn:uuid:")),
        "{b1}"
    );
    assert_eq!(b1["expansion"]["total"], 2);
    assert_eq!(b1["expansion"]["offset"], 0);
    let codes: Vec<&str> = b1["expansion"]["contains"]
        .as_array()
        .expect("contains")
        .iter()
        .filter_map(|c| c["code"].as_str())
        .collect();
    assert_eq!(codes, vec![DISEASE, FINDING]);

    let (s2, b2) = get(
        h,
        &format!("/{version}/ValueSet/$expand"),
        &[("url", &isa), ("count", "1"), ("offset", "1")],
    )
    .await;
    assert_eq!(s2, 200, "{b2}");
    assert_eq!(b2["expansion"]["total"], 2);
    assert_eq!(b2["expansion"]["offset"], 1);
    assert_eq!(b2["expansion"]["contains"].as_array().unwrap().len(), 1);
    assert_eq!(b2["expansion"]["contains"][0]["code"], FINDING);

    let wrong =
        format!("http://snomed.info/sct/900000000000207008/version/20200131?fhir_vs=isa/{FINDING}");
    let (s404, b404) = get(
        h,
        &format!("/{version}/ValueSet/$expand"),
        &[("url", &wrong)],
    )
    .await;
    assert_eq!(s404, 404, "{b404}");
    assert_eq!(b404["issue"][0]["code"], "not-found");

    let (s400, b400) = get(
        h,
        &format!("/{version}/ValueSet/$expand"),
        &[("url", &isa), ("context", "Patient")],
    )
    .await;
    assert_eq!(s400, 400, "{b400}");
    assert_eq!(b400["issue"][0]["code"], "not-supported");
    (b1, b2, b404, b400)
}

#[tokio::test]
async fn r3_expand_checks_members_total_offset_and_refusals() {
    let (b1, b2, b404, b400) = assert_expand_contract("r3").await;
    check_valid!(r3, ValueSet, b1);
    check_valid!(r3, ValueSet, b2);
    check_valid!(r3, OperationOutcome, b404);
    check_valid!(r3, OperationOutcome, b400);
}

#[tokio::test]
async fn r4_expand_checks_members_total_offset_and_refusals() {
    let (b1, b2, b404, b400) = assert_expand_contract("r4").await;
    check_valid!(r4, ValueSet, b1);
    check_valid!(r4, ValueSet, b2);
    check_valid!(r4, OperationOutcome, b404);
    check_valid!(r4, OperationOutcome, b400);
}

#[tokio::test]
async fn r5_expand_checks_members_total_offset_and_refusals() {
    let (b1, b2, b404, b400) = assert_expand_contract("r5").await;
    check_valid!(r5, ValueSet, b1);
    check_valid!(r5, ValueSet, b2);
    check_valid!(r5, OperationOutcome, b404);
    check_valid!(r5, OperationOutcome, b400);
}
