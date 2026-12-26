//! Synthetic clinical-safety acceptance suite (`tasks.md`):
//!
//! 1. Corrected clinical result (`Observation` v1 -> v2 amended) is returned by
//!    current reads and searches, while `vread` (`/_history/1`) preserves the
//!    earlier preliminary result.
//! 2. Allergy status assertions — confirmed "no known allergy" (SNOMED
//!    `716186003`), section explicitly "unavailable" (`emptyReason`), and
//!    "missing section" — remain distinct on write and readback.
//! 3. Medication order `status`, `intent`, and negation (`doNotPerform: true`)
//!    survive round-trip, and cross-release R5 -> R4 conversion surfaces data
//!    loss explicitly (`LossReport` / `strict()`).
//! 4. Same MRN under two distinct assigning systems never merges across
//!    qualified search, unqualified search, or `If-None-Exist` conditional
//!    create.

use std::sync::Arc;

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use fhir::r5::resources::{AllergyIntolerance, Composition, MedicationRequest, Observation};
use fhir::validate::Validate;
use fhir_axum::app::boot;
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use pasetors::keys::Generate;
use serde_json::{json, Value};
use tower::ServiceExt;

const FHIR_JSON: &str = "application/fhir+json";

fn sampled_clinical_map() -> RelMap {
    let mut map = RelMap::bundled("r5").expect("bundled r5 map");
    map.resources.retain(|name, _| {
        matches!(
            name.as_str(),
            "Patient" | "Observation" | "AllergyIntolerance" | "Composition" | "MedicationRequest"
        )
    });
    assert_eq!(map.resources.len(), 5);
    map
}

fn mint_token(
    kp: &pasetors::keys::AsymmetricKeyPair<pasetors::version4::V4>,
    subject: &str,
) -> String {
    use pasetors::claims::Claims;
    let mut claims = Claims::new().expect("claims");
    claims.subject(subject).expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &kp.secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign");
    format!("Bearer {token}")
}

async fn call(
    router: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let body = match body {
        Some(s) => Body::from(s),
        None => Body::empty(),
    };
    let resp = router
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf8"))
}

fn put_headers(auth: &str) -> [(&str, &str); 3] {
    [
        ("authorization", auth),
        ("content-type", FHIR_JSON),
        ("accept", FHIR_JSON),
    ]
}

fn sorted_search_ids(bundle_body: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(bundle_body).expect("bundle json");
    let mut ids: Vec<String> = v["entry"]
        .as_array()
        .expect("entry array")
        .iter()
        .map(|e| e["resource"]["id"].as_str().expect("entry id").to_string())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn synthetic_clinical_acceptance_suite() {
    let root = std::env::temp_dir().join(format!(
        "fhir-axum-clinical-acceptance-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let assets = root.join("assets");
    let export_dir = root.join("exports");
    std::fs::create_dir_all(&assets).expect("assets dir");
    std::fs::create_dir_all(&export_dir).expect("export dir");

    let db = root.join("fhir.sqlite");
    let map = sampled_clinical_map();
    let store = SqliteStore::open(&db, Arc::new(map.clone()))
        .await
        .expect("open sqlite");
    store
        .init("clinical-acceptance")
        .await
        .expect("init sqlite");
    drop(store);
    std::fs::write(
        assets.join("fhir-sqlite-relmap-r5.json.gz"),
        map.to_gz_bytes().expect("encode relmap"),
    )
    .expect("write relmap");

    let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
        .expect("generate keypair");
    let auth = mint_token(&kp, "dr-accept");

    std::env::set_var(
        fhir_axum::auth::ENV_PUBLIC_KEY,
        hex::encode(kp.public.as_bytes()),
    );
    std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
    std::env::set_var("FHIR_AXUM_DB", db.to_str().expect("utf8 db"));
    std::env::set_var("FHIR_AXUM_ASSETS", assets.to_str().expect("utf8 assets"));
    std::env::set_var(
        "FHIR_AXUM_EXPORT_DIR",
        export_dir.to_str().expect("utf8 export_dir"),
    );
    std::env::set_var("FHIR_AXUM_EXPORT_TTL_SECS", "3600");
    std::env::remove_var("FHIR_AXUM_ADMIN_BIND");
    std::env::remove_var(fhir_axum::terminology::ENV_RF2);

    let (_ctx, app) = boot(Environment::Test).await.expect("boot app");

    // -----------------------------------------------------------------------
    // Criterion 1 & 4 setup: Patient under Hospital A with MRN-10042.
    // -----------------------------------------------------------------------
    let pat_a = json!({
        "resourceType": "Patient",
        "id": "pat-hosp-a",
        "identifier": [{
            "system": "urn:oid:2.16.840.1.113883.3.100.1",
            "value": "MRN-10042"
        }],
        "name": [{ "family": "Alpha" }]
    })
    .to_string();
    let (st, b) = call(
        &app,
        Method::PUT,
        "/r5/Patient/pat-hosp-a",
        &put_headers(&auth),
        Some(pat_a),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "Patient A: {b}");

    // 1. Corrected clinical result is current while vread preserves v1.
    let obs_v1 = json!({
        "resourceType": "Observation",
        "id": "obs-k",
        "status": "preliminary",
        "code": {
            "coding": [{
                "system": "http://loinc.org",
                "code": "2823-3",
                "display": "Potassium [Moles/volume] in Serum or Plasma"
            }]
        },
        "subject": { "reference": "Patient/pat-hosp-a" },
        "valueQuantity": {
            "value": 6.8,
            "unit": "mmol/L",
            "system": "http://unitsofmeasure.org",
            "code": "mmol/L"
        }
    })
    .to_string();
    let (st, b) = call(
        &app,
        Method::PUT,
        "/r5/Observation/obs-k",
        &put_headers(&auth),
        Some(obs_v1),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "obs v1: {b}");

    let obs_v2 = json!({
        "resourceType": "Observation",
        "id": "obs-k",
        "status": "amended",
        "code": {
            "coding": [{
                "system": "http://loinc.org",
                "code": "2823-3",
                "display": "Potassium [Moles/volume] in Serum or Plasma"
            }]
        },
        "subject": { "reference": "Patient/pat-hosp-a" },
        "valueQuantity": {
            "value": 4.1,
            "unit": "mmol/L",
            "system": "http://unitsofmeasure.org",
            "code": "mmol/L"
        }
    })
    .to_string();
    let (st, b) = call(
        &app,
        Method::PUT,
        "/r5/Observation/obs-k",
        &[
            ("authorization", &auth),
            ("content-type", FHIR_JSON),
            ("accept", FHIR_JSON),
            ("if-match", "W/\"1\""),
        ],
        Some(obs_v2),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "obs v2 amendment: {b}");

    let (st, cur_body) = call(
        &app,
        Method::GET,
        "/r5/Observation/obs-k",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "current obs read: {cur_body}");
    let cur_val: Value = serde_json::from_str(&cur_body).expect("cur obs json");
    assert_eq!(cur_val["meta"]["versionId"], "2");
    assert_eq!(cur_val["status"], "amended");
    assert_eq!(cur_val["valueQuantity"]["value"], 4.1);
    let cur_typed: Observation = serde_json::from_value(cur_val).expect("R5 Observation v2");
    assert!(cur_typed.validate().is_empty());

    let (st, search_body) = call(
        &app,
        Method::GET,
        "/r5/Observation?code=http://loinc.org|2823-3",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "obs search: {search_body}");
    let sb: Value = serde_json::from_str(&search_body).expect("search json");
    let obs_entries = sb["entry"].as_array().expect("obs entries");
    assert_eq!(obs_entries.len(), 1);
    assert_eq!(obs_entries[0]["resource"]["status"], "amended");
    assert_eq!(obs_entries[0]["resource"]["valueQuantity"]["value"], 4.1);

    let (st, v1_body) = call(
        &app,
        Method::GET,
        "/r5/Observation/obs-k/_history/1",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "vread obs v1: {v1_body}");
    let v1_val: Value = serde_json::from_str(&v1_body).expect("v1 obs json");
    assert_eq!(v1_val["meta"]["versionId"], "1");
    assert_eq!(v1_val["status"], "preliminary");
    assert_eq!(v1_val["valueQuantity"]["value"], 6.8);
    let v1_typed: Observation = serde_json::from_value(v1_val).expect("R5 Observation v1");
    assert!(v1_typed.validate().is_empty());

    // -----------------------------------------------------------------------
    // Criterion 2: Allergy none-known / unavailable / missing section distinct.
    // -----------------------------------------------------------------------
    let ai_nka = json!({
        "resourceType": "AllergyIntolerance",
        "id": "ai-nka",
        "clinicalStatus": {
            "coding": [{
                "system": "http://terminology.hl7.org/CodeSystem/allergyintolerance-clinical",
                "code": "active"
            }]
        },
        "verificationStatus": {
            "coding": [{
                "system": "http://terminology.hl7.org/CodeSystem/allergyintolerance-verification",
                "code": "confirmed"
            }]
        },
        "code": {
            "coding": [{
                "system": "http://snomed.info/sct",
                "code": "716186003",
                "display": "No known allergy"
            }]
        },
        "patient": { "reference": "Patient/pat-hosp-a" }
    })
    .to_string();
    let (st, b) = call(
        &app,
        Method::PUT,
        "/r5/AllergyIntolerance/ai-nka",
        &put_headers(&auth),
        Some(ai_nka),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "AllergyIntolerance NKA: {b}");

    let comp_base = |id: &str, sections: Value| {
        json!({
            "resourceType": "Composition",
            "id": id,
            "status": "final",
            "type": { "coding": [{ "system": "http://loinc.org", "code": "60591-5" }] },
            "subject": [{ "reference": "Patient/pat-hosp-a" }],
            "date": "2026-12-08T10:00:00Z",
            "author": [{ "display": "Clinic System" }],
            "title": "Patient Summary",
            "section": sections
        })
        .to_string()
    };

    let comp_nka = comp_base(
        "comp-nka",
        json!([{
            "title": "Allergies",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "48765-2" }] },
            "entry": [{ "reference": "AllergyIntolerance/ai-nka" }]
        }]),
    );
    let comp_unavail = comp_base(
        "comp-unavail",
        json!([{
            "title": "Allergies",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "48765-2" }] },
            "emptyReason": {
                "coding": [{
                    "system": "http://terminology.hl7.org/CodeSystem/list-empty-reason",
                    "code": "unavailable",
                    "display": "Unavailable"
                }]
            }
        }]),
    );
    let comp_missing = comp_base(
        "comp-missing",
        json!([{
            "title": "Active Problems",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "11450-4" }] },
            "emptyReason": {
                "coding": [{
                    "system": "http://terminology.hl7.org/CodeSystem/list-empty-reason",
                    "code": "nilknown"
                }]
            }
        }]),
    );

    for (cid, payload) in [
        ("comp-nka", comp_nka),
        ("comp-unavail", comp_unavail),
        ("comp-missing", comp_missing),
    ] {
        let (st, b) = call(
            &app,
            Method::PUT,
            &format!("/r5/Composition/{cid}"),
            &put_headers(&auth),
            Some(payload),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "PUT Composition {cid}: {b}");
    }

    let (st, ai_body) = call(
        &app,
        Method::GET,
        "/r5/AllergyIntolerance/ai-nka",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "read AllergyIntolerance: {ai_body}");
    let ai_typed: AllergyIntolerance =
        serde_json::from_str(&ai_body).expect("R5 AllergyIntolerance");
    assert!(ai_typed.validate().is_empty());
    assert_eq!(
        ai_typed.code.as_ref().expect("code").coding[0]
            .code
            .as_ref()
            .expect("sct code")
            .0,
        "716186003"
    );

    async fn read_comp(app: &Router, auth: &str, id: &str) -> Composition {
        let (st, body) = call(
            app,
            Method::GET,
            &format!("/r5/Composition/{id}"),
            &[("authorization", auth)],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "GET Composition {id}: {body}");
        let typed: Composition = serde_json::from_str(&body).expect("R5 Composition");
        assert!(typed.validate().is_empty(), "{id} validation failed");
        typed
    }

    let nka = read_comp(&app, &auth, "comp-nka").await;
    assert_eq!(nka.section.len(), 1);
    assert_eq!(
        nka.section[0].entry[0]
            .reference
            .as_ref()
            .expect("entry ref")
            .0,
        "AllergyIntolerance/ai-nka"
    );
    assert!(nka.section[0].empty_reason.is_none());

    let unavail = read_comp(&app, &auth, "comp-unavail").await;
    assert_eq!(unavail.section.len(), 1);
    assert!(unavail.section[0].entry.is_empty());
    assert_eq!(
        unavail.section[0]
            .empty_reason
            .as_ref()
            .expect("emptyReason")
            .coding[0]
            .code
            .as_ref()
            .expect("reason code")
            .0,
        "unavailable"
    );

    let missing = read_comp(&app, &auth, "comp-missing").await;
    assert!(missing.section.iter().all(|s| {
        s.code
            .as_ref()
            .and_then(|c| c.coding.first())
            .and_then(|cd| cd.code.as_ref())
            .map(|c| c.0.as_str())
            != Some("48765-2")
    }));

    // -----------------------------------------------------------------------
    // Criterion 3: Medication order status/intent/negation + lossy conversion.
    // -----------------------------------------------------------------------
    let med_neg = json!({
        "resourceType": "MedicationRequest",
        "id": "med-neg",
        "status": "active",
        "intent": "order",
        "doNotPerform": true,
        "medication": {
            "concept": {
                "coding": [{
                    "system": "http://www.nlm.nih.gov/research/umls/rxnorm",
                    "code": "7980",
                    "display": "penicillin G"
                }]
            }
        },
        "subject": { "reference": "Patient/pat-hosp-a" }
    })
    .to_string();
    let (st, b) = call(
        &app,
        Method::PUT,
        "/r5/MedicationRequest/med-neg",
        &put_headers(&auth),
        Some(med_neg),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "MedicationRequest: {b}");

    let (st, med_body) = call(
        &app,
        Method::GET,
        "/r5/MedicationRequest/med-neg",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "read MedicationRequest: {med_body}");
    let med_json: Value = serde_json::from_str(&med_body).expect("med json");
    assert_eq!(med_json["status"], "active");
    assert_eq!(med_json["intent"], "order");
    assert_eq!(med_json["doNotPerform"], true);
    let med_typed: MedicationRequest =
        serde_json::from_value(med_json.clone()).expect("R5 MedicationRequest");
    assert!(med_typed.validate().is_empty());
    assert!(med_typed.do_not_perform.expect("do_not_perform").0);

    let converted = fhir::convert::between::<fhir::r5::R5, fhir::r4::R4>(&med_json);
    assert_eq!(converted.value["status"], "active");
    assert_eq!(converted.value["intent"], "order");
    assert_eq!(converted.value["doNotPerform"], true);
    assert!(!converted.report.is_lossless());
    assert!(converted.report.discarded_data());
    assert!(converted.report.iter().any(|l| {
        l.path == "MedicationRequest.medication"
            && l.kind == fhir::convert::LossKind::ElementRemoved
    }));
    assert!(converted.strict().is_err());

    // -----------------------------------------------------------------------
    // Criterion 4: Same MRN under two assigning systems never merges.
    // -----------------------------------------------------------------------
    let pat_b = json!({
        "resourceType": "Patient",
        "id": "pat-hosp-b",
        "identifier": [{
            "system": "urn:oid:2.16.840.1.113883.3.200.2",
            "value": "MRN-10042"
        }],
        "name": [{ "family": "Bravo" }]
    })
    .to_string();
    let (st, b) = call(
        &app,
        Method::PUT,
        "/r5/Patient/pat-hosp-b",
        &put_headers(&auth),
        Some(pat_b.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "Patient B: {b}");

    // Conditional create scoped to System B finds only pat-hosp-b (200), not pat-hosp-a.
    let (st, cond_body) = call(
        &app,
        Method::POST,
        "/r5/Patient",
        &[
            ("authorization", &auth),
            ("content-type", FHIR_JSON),
            ("accept", FHIR_JSON),
            (
                "if-none-exist",
                "identifier=urn:oid:2.16.840.1.113883.3.200.2|MRN-10042",
            ),
        ],
        Some(pat_b),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "conditional create match B: {cond_body}"
    );
    let cond_val: Value = serde_json::from_str(&cond_body).expect("cond json");
    assert_eq!(cond_val["id"], "pat-hosp-b");

    let (st, b_a) = call(
        &app,
        Method::GET,
        "/r5/Patient?identifier=urn:oid:2.16.840.1.113883.3.100.1|MRN-10042",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sorted_search_ids(&b_a), ["pat-hosp-a"]);

    let (st, b_b) = call(
        &app,
        Method::GET,
        "/r5/Patient?identifier=urn:oid:2.16.840.1.113883.3.200.2|MRN-10042",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sorted_search_ids(&b_b), ["pat-hosp-b"]);

    let (st, b_both) = call(
        &app,
        Method::GET,
        "/r5/Patient?identifier=MRN-10042",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sorted_search_ids(&b_both), ["pat-hosp-a", "pat-hosp-b"]);

    let _ = std::fs::remove_dir_all(&root);
}
