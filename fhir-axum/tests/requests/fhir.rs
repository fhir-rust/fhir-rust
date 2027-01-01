//! The FHIR endpoints, against a real store.
//!
//! These were verified by hand with curl first, which is not the same as being
//! tested: a manual check proves the code worked once, on one machine, at one
//! moment. This file is what keeps it working.
//!
//! There is no mock store. The interesting behaviour here is precisely the
//! translation between the store's distinctions and HTTP's — deleted versus
//! never-existed, stale version versus current — and a mock would be asserting
//! that the test author understands those, not that the code does.

use std::sync::OnceLock;

use super::request;
use serial_test::serial;

const FHIR_JSON: &str = "application/fhir+json";

/// A throwaway issuer for the suite.
///
/// There is no unauthenticated path to test through any more, so every request
/// that reaches a handler carries a real token verified by a real signature.
/// The keypair is generated once per binary: the public half goes into the
/// environment before the app boots, the private half stays here to mint.
fn issuer() -> &'static pasetors::keys::AsymmetricKeyPair<pasetors::version4::V4> {
    use pasetors::keys::Generate;
    static KP: OnceLock<pasetors::keys::AsymmetricKeyPair<pasetors::version4::V4>> =
        OnceLock::new();
    KP.get_or_init(|| {
        pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
            .expect("generate test keypair")
    })
}

/// `Authorization` value for a principal.
pub(super) fn bearer(subject: &str) -> String {
    use pasetors::claims::Claims;
    let mut claims = Claims::new().expect("claims");
    claims.subject(subject).expect("subject");
    let token = pasetors::version4::PublicToken::sign(
        &issuer().secret,
        &claims.to_string().expect("claims json"),
        None,
        None,
    )
    .expect("sign test token");
    format!("Bearer {token}")
}

/// A scratch database with the R5 schema installed, shared by every test here.
///
/// Shared because the store is a process-global `OnceLock`: initialising it
/// twice in one test binary is impossible, so tests coexist in one database and
/// keep out of each other's way by using distinct resource ids rather than
/// distinct databases.
pub(super) async fn store_ready() {
    static ONCE: OnceLock<()> = OnceLock::new();
    if ONCE.get().is_some() {
        return;
    }
    // Before anything boots: the app refuses to start without this.
    unsafe {
        std::env::set_var(
            fhir_axum::auth::ENV_PUBLIC_KEY,
            hex::encode(issuer().public.as_bytes()),
        );
    }
    let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-scratch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let db = dir.join("fhir.sqlite");

    // Install through the library, the way an operator would: this service
    // deliberately does not own schema installation.
    let bytes = std::fs::read(assets.join("fhir-sqlite-relmap-r5.json.gz"))
        .expect("relmap asset; run from a checkout with fhir-sqlite beside it");
    let map = fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect("relmap decodes");
    let s = fhir_sqlite_store::sqlite::SqliteStore::open(&db, std::sync::Arc::new(map))
        .await
        .expect("open");
    s.init("test").await.expect("install schema");
    drop(s);

    fhir_axum::store::init(fhir_axum::store::BackendConfig::Sqlite {
        db_path: db.to_str().expect("utf-8"),
        assets_dir: assets.to_str().expect("utf-8"),
    })
    .await
    .expect("mount");
    let _ = ONCE.set(());
}

/// Parse a response body. Generic over the response type so this does not have
/// to name `axum_test`'s type, which Loco re-exports but does not expose by
/// name in its prelude.
pub(super) fn body_of(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("response is JSON")
}

#[tokio::test]
#[serial]
async fn metadata_lists_what_is_actually_served() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(
            res.headers()
                .get("content-type")
                .map(|v| v.to_str().unwrap()),
            Some(FHIR_JSON),
            "plain application/json is wrong enough that conformance tooling rejects it"
        );
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "CapabilityStatement");
        assert_eq!(body["fhirVersion"], "5.0.0");
        assert!(
            body["rest"][0]["resource"]
                .as_array()
                .is_some_and(|r| r.len() > 100),
            "a CapabilityStatement that lists almost nothing is a sign the map did not load"
        );
    })
    .await;
}

/// The CapabilityStatement must name every interaction the router serves.
///
/// It did not. The routes have carried `POST`, `PUT` and `DELETE` since they
/// were written, while `metadata` advertised `read`, `vread` and `search-type`
/// alone — so a client doing conformance-driven discovery would have concluded
/// this server was read-only and never attempted a write.
///
/// `A7.12` is normally read as "do not declare what you cannot do". This is the
/// same requirement in the other direction, and it went unnoticed because
/// nothing compared the two lists. That is the shape `U11a` names: where two
/// artifacts must agree, assert the agreement, because each is self-consistent
/// while contradicting the other.
#[tokio::test]
#[serial]
async fn metadata_declares_every_interaction_the_router_serves() {
    store_ready().await;
    request(|request, _ctx| async move {
        let body = body_of(
            &request
                .get("/r5/metadata")
                .add_header("authorization", &bearer("dr-who"))
                .await
                .text(),
        );
        let res = &body["rest"][0]["resource"];
        let patient = res
            .as_array()
            .expect("resource array")
            .iter()
            .find(|r| r["type"] == "Patient")
            .expect("Patient must be listed");
        let declared: Vec<&str> = patient["interaction"]
            .as_array()
            .expect("interaction array")
            .iter()
            .filter_map(|i| i["code"].as_str())
            .collect();
        // Keep this list in step with `controllers::fhir::routes`.
        for want in [
            "read",
            "vread",
            "search-type",
            "create",
            "update",
            "delete",
            "history-instance",
            "history-type",
        ] {
            assert!(
                declared.contains(&want),
                "the router serves `{want}` but the CapabilityStatement does not \
                 declare it; a conformance-driven client would never try it. \
                 Declared: {declared:?}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_unmounted_version_says_what_is_mounted() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .get("/r3/Patient/anything")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 404);
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "OperationOutcome");
        // Naming the mounted versions turns a dead end into a diagnosis.
        assert!(
            body["issue"][0]["diagnostics"]
                .as_str()
                .is_some_and(|d| d.contains("r5")),
            "the error should name what is served: {body}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn vread_rejects_non_integer_vid_with_operation_outcome() {
    store_ready().await;
    request(|request, _ctx| async move {
        let auth = bearer("dr-who");
        let res = request
            .get("/r5/Patient/pat-1/_history/foo")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(res.status_code(), 400);
        let ct = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.starts_with(FHIR_JSON), "content-type was {ct:?}");
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "OperationOutcome");
        assert!(
            !res.text().contains("foo"),
            "vread refusal must not echo submitted vid"
        );

        // Version routing check runs before vid parsing (`SV2.2`).
        let res = request
            .get("/r2/Patient/pat-1/_history/foo")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(res.status_code(), 404);
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "OperationOutcome");
        assert!(
            body["issue"][0]["diagnostics"]
                .as_str()
                .is_some_and(|d| d.contains("r5")),
            "expected version refusal before vid parse: {body}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn create_read_update_delete_round_trip() {
    store_ready().await;
    request(|request, _ctx| async move {
        // Create. The server assigns the id; a client-supplied one on POST is
        // what PUT is for.
        let res = request
            .post("/r5/Observation")
            .add_header("authorization", &bearer("dr-who"))
            .text(
                r#"{"resourceType":"Observation","status":"final",
                    "code":{"text":"Synthetic assay"},
                    "valueQuantity":{"value":9.60,"unit":"mg/dL"}}"#,
            )
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 201);
        let location = res
            .headers()
            .get("location")
            .expect("Location header")
            .to_str()
            .expect("utf-8")
            .to_string();
        let id = location.rsplit('/').nth(2).expect("id").to_string();
        assert!(!id.is_empty());

        // Read. The decimal must survive the whole path — HTTP in, shredded
        // into relational tables, reconstructed, HTTP out.
        let res = request
            .get(&format!("/r5/Observation/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        assert_eq!(
            body["valueQuantity"]["value"].to_string(),
            "9.60",
            "decimal precision was lost; M3.6 requires the written form to survive"
        );
        assert_eq!(body["meta"]["versionId"], "1");
        assert_eq!(
            res.headers().get("etag").map(|v| v.to_str().unwrap()),
            Some("W/\"1\"")
        );

        // Update at the version we hold.
        let res = request
            .put(&format!("/r5/Observation/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-match", "W/\"1\"")
            .text(format!(
                r#"{{"resourceType":"Observation","id":"{id}","status":"amended","code":{{"text":"Synthetic assay"}}}}"#
            ))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 200);

        // The same request again is now stale, and must be refused rather than
        // silently discarding whatever landed in between.
        let res = request
            .put(&format!("/r5/Observation/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-match", "W/\"1\"")
            .text(format!(
                r#"{{"resourceType":"Observation","id":"{id}","status":"final"}}"#
            ))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 412, "stale write was not refused");

        // Delete, then again: FHIR delete is idempotent, so a client retrying
        // after a dropped response must not be told it failed.
        let res = request
            .delete(&format!("/r5/Observation/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 204);
        let res = request
            .delete(&format!("/r5/Observation/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 204, "delete is not idempotent");

        // Gone, not missing. A caller that once held this record must be able
        // to tell the difference.
        let res = request
            .get(&format!("/r5/Observation/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 410);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_body_that_disagrees_with_the_url_is_refused() {
    store_ready().await;
    request(|request, _ctx| async move {
        // Either interpretation would silently discard what the caller meant.
        let res = request
            .put("/r5/Observation/abc")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Observation","id":"different","status":"final"}"#)
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 400);

        // A resourceType that disagrees with the path is the same mistake.
        let res = request
            .put("/r5/Observation/abc")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Patient","id":"abc"}"#)
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 400);

        // An If-Match that is present but unparseable is an error, not a
        // shrug: a client asking for optimistic concurrency and not getting it
        // is worse off than one told no.
        let seed = request
            .put("/r5/Observation/abc")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Observation","id":"abc","status":"final","code":{"text":"Synthetic assay"}}"#)
            .content_type(FHIR_JSON)
            .await;
        assert!(
            matches!(seed.status_code().as_u16(), 200 | 201),
            "seed PUT failed: {} {}",
            seed.status_code(),
            seed.text()
        );
        let before_ver = body_of(&seed.text())["meta"]["versionId"]
            .as_str()
            .expect("versionId")
            .to_string();

        for bad in [
            "not-a-version",
            "W/1",
            "\"1\"",
            "1",
            "W/\"1",
            "W/1\"",
            "W/\"+1\"",
            "W/\"-1\"",
            "W/\"\"",
        ] {
            let res = request
                .put("/r5/Observation/abc")
                .add_header("authorization", &bearer("dr-who"))
                .add_header("if-match", bad)
                .text(r#"{"resourceType":"Observation","id":"abc","status":"amended","code":{"text":"Synthetic assay"}}"#)
                .content_type(FHIR_JSON)
                .await;
            assert_eq!(res.status_code(), 400, "If-Match={bad:?} must refuse");
            let body = body_of(&res.text());
            assert_eq!(body["resourceType"], "OperationOutcome");
        }

        // Duplicate If-Match headers must also refuse without mutating.
        let res = request
            .put("/r5/Observation/abc")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-match", "W/\"1\"")
            .add_header("if-match", "W/\"1\"")
            .text(r#"{"resourceType":"Observation","id":"abc","status":"amended","code":{"text":"Synthetic assay"}}"#)
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 400, "duplicate If-Match must refuse");
        let after = request
            .get("/r5/Observation/abc")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            body_of(&after.text())["meta"]["versionId"],
            before_ver,
            "refused If-Match must not bump stored version"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn history_shows_every_version_including_the_deletion() {
    store_ready().await;
    request(|request, _ctx| async move {
        super::backend_contract::history_and_reconstruction(&request, &bearer("dr-who")).await;
    })
    .await;
}

/// RCA-TEST-8: a supplied paging value that is out of range or malformed is a
/// 400 naming the parameter, never the default, a clamp or a fallback.
#[tokio::test]
#[serial]
async fn invalid_paging_parameters_are_rejected_not_replaced() {
    store_ready().await;
    request(|request, _ctx| async move {
        for (path, name) in [
            ("/r5/Observation?_count=0", "_count"),
            ("/r5/Observation?_count=-1", "_count"),
            ("/r5/Observation?_count=1001", "_count"),
            ("/r5/Observation?_count=abc", "_count"),
            ("/r5/Observation?_count=", "_count"),
            ("/r5/Observation?_offset=-1", "_offset"),
            ("/r5/Observation?_offset=abc", "_offset"),
            ("/r5/Observation?_total=maybe", "_total"),
            ("/r5/_history?_count=0", "_count"),
            ("/r5/_history?_count=1001", "_count"),
            ("/r5/_history?_count=abc", "_count"),
        ] {
            let res = request
                .get(path)
                .add_header("authorization", &bearer("dr-who"))
                .await;
            assert_eq!(res.status_code(), 400, "{path}");
            assert!(res.text().contains(name), "{path}: {}", res.text());
        }
        // Boundaries and absence are accepted.
        for path in [
            "/r5/Observation?_count=1",
            "/r5/Observation?_count=1000",
            "/r5/Observation?_offset=0",
            "/r5/Observation",
        ] {
            assert_eq!(
                request
                    .get(path)
                    .add_header("authorization", &bearer("dr-who"))
                    .await
                    .status_code(),
                200,
                "{path}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn search_returns_a_bundle_and_respects_paging() {
    store_ready().await;
    request(|request, _ctx| async move {
        for i in 0..3 {
            let res = request
                .put(&format!("/r5/Observation/srch-{i}"))
                .add_header("authorization", &bearer("dr-who"))
                .text(format!(
                    r#"{{"resourceType":"Observation","id":"srch-{i}","status":"registered","code":{{"text":"Synthetic assay"}}}}"#
                ))
                .content_type(FHIR_JSON)
                .await;
            assert!(res.status_code().is_success());
        }

        let res = request
            .get("/r5/Observation?status=registered&_total=accurate")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "Bundle");
        assert_eq!(body["type"], "searchset");
        assert_eq!(body["total"], 3);
        assert_eq!(body["entry"].as_array().map(Vec::len), Some(3));

        // `_count` bounds the page; `_total` must keep counting every match, or
        // a client cannot tell how far it has to page.
        let res = request
            .get("/r5/Observation?status=registered&_count=2&_total=accurate")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        let body = body_of(&res.text());
        assert_eq!(body["entry"].as_array().map(Vec::len), Some(2));
        assert_eq!(body["total"], 3, "_total must ignore paging");

        // Control parameters must not be mistaken for search criteria.
        let res = request
            .get("/r5/Observation?status=registered&_offset=2")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(
            body_of(&res.text())["entry"].as_array().map(Vec::len),
            Some(1)
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn include_and_revinclude_resolve_references() {
    store_ready().await;
    request(|request, _ctx| async move {
        for (path, body) in [
            (
                "/r5/Practitioner/prac-inc",
                r#"{"resourceType":"Practitioner","id":"prac-inc"}"#.to_string(),
            ),
            (
                "/r5/Patient/pt-inc",
                r#"{"resourceType":"Patient","id":"pt-inc",
                    "name":[{"family":"Includeme"}],
                    "generalPractitioner":[{"reference":"Practitioner/prac-inc"}]}"#
                    .to_string(),
            ),
            (
                "/r5/Encounter/enc-inc",
                r#"{"resourceType":"Encounter","id":"enc-inc","status":"completed",
                    "subject":{"reference":"Patient/pt-inc"}}"#
                    .to_string(),
            ),
        ] {
            let res = request
                .put(path)
                .add_header("authorization", &bearer("dr-who"))
                .text(body)
                .content_type(FHIR_JSON)
                .await;
            assert!(res.status_code().is_success(), "seed {path}");
        }

        // _include resolves the forward reference; modes distinguish the
        // match from the inclusion (SV2.16).
        let res = request
            .get("/r5/Patient?family=Includeme&_include=Patient:general-practitioner")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let entries = body["entry"].as_array().expect("entries");
        assert_eq!(entries.len(), 2, "{body}");
        assert_eq!(entries[0]["resource"]["resourceType"], "Patient");
        assert_eq!(entries[0]["search"]["mode"], "match");
        assert_eq!(entries[1]["resource"]["resourceType"], "Practitioner");
        assert_eq!(entries[1]["search"]["mode"], "include");

        // A target-type filter that matches nothing filters the include out
        // without failing the search.
        let res = request
            .get("/r5/Patient?family=Includeme&_include=Patient:general-practitioner:Organization")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        let body = body_of(&res.text());
        assert_eq!(body["entry"].as_array().map(Vec::len), Some(1), "{body}");

        // _revinclude finds what points here.
        let res = request
            .get("/r5/Patient?family=Includeme&_revinclude=Encounter:subject")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let entries = body["entry"].as_array().expect("entries");
        assert_eq!(entries.len(), 2, "{body}");
        assert_eq!(entries[1]["resource"]["resourceType"], "Encounter");
        assert_eq!(entries[1]["search"]["mode"], "include");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn includes_are_refused_by_name_never_dropped() {
    // A silently dropped include returns less than the client asked for
    // while looking complete — every invalid form refuses (SV2.16).
    store_ready().await;
    request(|request, _ctx| async move {
        for (query, expect) in [
            ("_include=Observation:subject", "source type"),
            ("_include=Patient:family", "not a reference parameter"),
            ("_include:iterate=Patient:link", "iterate"),
            ("_revinclude=Nonexistent:subject", "unknown resource type"),
            ("_include=Patient", "expected <type>:<param>"),
            (
                "_include=Patient:general-practitioner:",
                "must not be empty",
            ),
            (
                "_include=Patient:general-practitioner:NoSuchType",
                "unknown target resource type",
            ),
            ("_include=Patient:general-practitioner:Binary", "not valid"),
        ] {
            let res = request
                .get(&format!("/r5/Patient?{query}"))
                .add_header("authorization", &bearer("dr-who"))
                .await;
            assert_eq!(res.status_code(), 400, "{query} must refuse");
            let body = res.text();
            assert!(
                body.contains(expect),
                "{query}: refusal must name the problem ({expect:?}): {body}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn metadata_declares_search_includes() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        let body = body_of(&res.text());
        let resources = body["rest"][0]["resource"].as_array().expect("resources");
        let patient = resources
            .iter()
            .find(|r| r["type"] == "Patient")
            .expect("Patient declared");
        let includes = patient["searchInclude"].as_array().expect("searchInclude");
        assert!(
            includes.contains(&serde_json::json!("Patient:general-practitioner")),
            "the compiled reference parameters must be discoverable (SV2.16): {includes:?}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn type_and_system_history_serve_the_stated_slice() {
    store_ready().await;
    request(|request, _ctx| async move {
        // Two versions of one patient, then a created-and-deleted basic —
        // history must show all of it, newest first, deletions included.
        for (method_put, path, body) in [
            (
                true,
                "/r5/Patient/hist-p",
                r#"{"resourceType":"Patient","id":"hist-p"}"#,
            ),
            (
                true,
                "/r5/Patient/hist-p",
                r#"{"resourceType":"Patient","id":"hist-p","active":true}"#,
            ),
            (
                true,
                "/r5/Basic/hist-b",
                r#"{"resourceType":"Basic","id":"hist-b","code":{"text":"x"}}"#,
            ),
        ] {
            assert!(method_put);
            let res = request
                .put(path)
                .add_header("authorization", &bearer("dr-who"))
                .text(body.to_string())
                .content_type(FHIR_JSON)
                .await;
            assert!(res.status_code().is_success(), "seed {path}");
        }
        let res = request
            .delete("/r5/Basic/hist-b")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert!(res.status_code().is_success(), "delete hist-b");

        // Type-level: only that type, newest first, the deletion present as
        // an entry with no resource.
        let res = request
            .get("/r5/Basic/_history")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        assert_eq!(body["type"], "history");
        let entries = body["entry"].as_array().expect("entries");
        assert_eq!(entries.len(), 2, "{body}");
        assert_eq!(entries[0]["request"]["method"], "DELETE");
        assert!(
            entries[0].get("resource").is_none(),
            "a deletion carries no content"
        );
        assert_eq!(entries[1]["request"]["method"], "POST");

        // System-level spans types; _count bounds it.
        let res = request
            .get("/r5/_history?_count=100")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let entries = body["entry"].as_array().expect("entries");
        let types: std::collections::BTreeSet<&str> = entries
            .iter()
            .map(|e| {
                e["request"]["url"]
                    .as_str()
                    .unwrap()
                    .split('/')
                    .next()
                    .unwrap()
            })
            .collect();
        assert!(
            types.contains("Patient") && types.contains("Basic"),
            "system history must span types: {types:?}"
        );
        let res = request
            .get("/r5/_history?_count=1")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            body_of(&res.text())["entry"].as_array().map(Vec::len),
            Some(1)
        );

        // _since far in the future is empty; malformed _since and unknown
        // parameters are refused by name, never dropped (SV2.17).
        let res = request
            .get("/r5/_history?_since=9999-01-01T00:00:00Z")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            body_of(&res.text())["entry"].as_array().map(Vec::len),
            Some(0)
        );
        let res = request
            .get("/r5/_history?_since=yesterday")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("RFC 3339"));
        let res = request
            .get("/r5/Basic/_history?_at=2026")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("_at"), "{}", res.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn metadata_declares_history_scopes() {
    store_ready().await;
    request(|request, _ctx| async move {
        let body = body_of(
            &request
                .get("/r5/metadata")
                .add_header("authorization", &bearer("dr-who"))
                .await
                .text(),
        );
        let rest = &body["rest"][0];
        let system: Vec<&str> = rest["interaction"]
            .as_array()
            .expect("rest interaction")
            .iter()
            .filter_map(|i| i["code"].as_str())
            .collect();
        assert!(system.contains(&"history-system"), "{system:?}");
        let patient = rest["resource"]
            .as_array()
            .expect("resources")
            .iter()
            .find(|r| r["type"] == "Patient")
            .expect("Patient");
        let declared: Vec<&str> = patient["interaction"]
            .as_array()
            .expect("interactions")
            .iter()
            .filter_map(|i| i["code"].as_str())
            .collect();
        assert!(
            declared.contains(&"history-type") && declared.contains(&"history-instance"),
            "{declared:?}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn transaction_and_batch_bundles_are_refused_with_the_reason() {
    // SV2.18: the refusal is served to clients, not left as a bare 405.
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .post("/r5")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Bundle","type":"transaction","entry":[]}"#.to_string())
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 501);
        let body = res.text();
        assert!(
            body.contains("atomic") && body.contains("half-applied"),
            "the refusal must carry the reasoning: {body}"
        );

        let res = request
            .post("/r5")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Bundle","type":"batch","entry":[]}"#.to_string())
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 501);
        assert!(
            res.text().contains("unbuilt rather than rejected"),
            "batch is refused by its own name"
        );

        let res = request
            .post("/r5")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Patient"}"#.to_string())
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 400);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn reads_are_recorded_as_disclosures() {
    // "Who looked at this patient" is usually an audit's first question, and the
    // read path is where recording it is easiest to forget — it was missing here
    // until a check of the access log turned up empty.
    store_ready().await;
    let before = disclosure_count().await;
    request(|request, _ctx| async move {
        request
            .get("/r5/Observation/definitely-not-here")
            .add_header("authorization", &bearer("nurse"))
            .await;
        request
            .get("/r5/Observation?status=final")
            .add_header("authorization", &bearer("dr-who"))
            .await;
    })
    .await;
    let after = disclosure_count().await;
    assert!(
        after >= before + 2,
        "a failed read and a search should both be disclosures: {before} -> {after}"
    );
}

/// `SV3.1`: no FHIR read is answered without a verified credential.
///
/// The read handlers once looked at the token only inside `disclose`, which
/// records a rejected attempt and carries on — so an unauthenticated `GET`
/// returned the resource. This walks every read route the router serves (and
/// the export routes), with no token and with a token from another issuer.
/// Mutation-verified (`T11.10`): removing the `require_credential` layer from
/// `fhir::routes` turns the reads below into `200`s.
#[tokio::test]
#[serial]
async fn every_read_without_a_valid_token_is_refused() {
    use pasetors::claims::Claims;
    use pasetors::keys::Generate;
    store_ready().await;
    let before = disclosure_count().await;
    request(|request, _ctx| async move {
        // A resource that exists, so a leak would be a 200 with its body.
        let res = request
            .put("/r5/Patient/gate-1")
            .add_header("authorization", &bearer("dr-who"))
            .json(&serde_json::json!({"resourceType": "Patient", "id": "gate-1"}))
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "{}", res.text());

        let attacker =
            pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("kp");
        let mut claims = Claims::new().expect("claims");
        claims.subject("dr-who").expect("sub");
        let forged = pasetors::version4::PublicToken::sign(
            &attacker.secret,
            &claims.to_string().expect("claims json"),
            None,
            None,
        )
        .expect("sign");

        for path in [
            "/r5/Patient/gate-1",
            "/r5/Patient/gate-1/_history",
            "/r5/Patient/gate-1/_history/1",
            "/r5/Patient",
            "/r5/Patient?_id=gate-1",
            "/r5/Patient/_history",
            "/r5/_history",
            "/r5/$export",
            "/r5/$export-status/x",
            "/r5/$export-file/x/Patient",
        ] {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), 401, "no token: {path}");
            assert!(!res.text().contains("gate-1\""), "no token leaked: {path}");
            let res = request
                .get(path)
                .add_header("authorization", &format!("Bearer {forged}"))
                .await;
            assert_eq!(res.status_code(), 401, "forged token: {path}");
        }
        // The CapabilityStatement is gated too (SV3.1, owner decision 2026-11-26).
        assert_eq!(request.get("/r5/metadata").await.status_code(), 401);
    })
    .await;
    // Every refused attempt on a mounted version is still a disclosure row.
    let after = disclosure_count().await;
    assert!(
        after >= before + 20,
        "refused reads must still be logged: {before} -> {after}"
    );
}

/// A read keeps the stored `meta` and adds `versionId` to it. It used to
/// replace `meta` wholesale, so a security label written with the resource
/// never came back. Mutation-verified: inserting a fresh `meta` in
/// `stamp_version` fails the `security` assertion.
#[tokio::test]
#[serial]
async fn a_read_keeps_stored_meta_and_adds_the_version() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .put("/r5/Patient/meta-1")
            .add_header("authorization", &bearer("dr-who"))
            .json(&serde_json::json!({
                "resourceType": "Patient", "id": "meta-1",
                "meta": {"security": [{
                    "system": "http://terminology.hl7.org/CodeSystem/v3-Confidentiality",
                    "code": "R"
                }]}
            }))
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "{}", res.text());
        let res = request
            .get("/r5/Patient/meta-1")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let etag = res
            .headers()
            .get("etag")
            .map(|v| v.to_str().unwrap().to_string());
        let body = body_of(&res.text());
        assert_eq!(body["meta"]["security"][0]["code"], "R", "{body}");
        let v = body["meta"]["versionId"]
            .as_str()
            .expect("versionId")
            .to_string();
        assert_eq!(
            etag,
            Some(format!("W/\"{v}\"")),
            "body and ETag name one version"
        );
    })
    .await;
}

/// `PR12.5`: content is not served when its disclosure cannot be recorded.
///
/// A trigger on the access-log table makes every insert fail; a read of an
/// existing resource must then answer 503 with no resource in the body, and
/// succeed again once the log is writable. Fail-closed is the default (no
/// `FHIR_AXUM_DISCLOSURE_FAIL_OPEN` in the test environment). Shown to fail
/// (`T11.10`) with `disclose`'s refusal removed: the read returns 200.
/// `PR12.5` / `SV3.12`: every disclosure site (read incl. 304/404/410, vread,
/// conditional-create existing match, search, instance/type/system history,
/// and `$export-file`) fails closed with 503 + `OperationOutcome` and no PHI
/// when `log_access` cannot be recorded; succeeds when
/// `FHIR_AXUM_DISCLOSURE_FAIL_OPEN` is enabled; and returns to fail-closed once
/// restored. Shown to fail (`T11.10`) with `disclose`'s refusal removed.
#[tokio::test]
#[serial]
async fn a_read_whose_disclosure_cannot_be_recorded_is_refused() {
    struct FailOpenReset;
    impl Drop for FailOpenReset {
        fn drop(&mut self) {
            fhir_axum::controllers::fhir::set_disclosure_fail_open(false);
        }
    }

    struct TriggerReset(std::path::PathBuf);
    impl Drop for TriggerReset {
        fn drop(&mut self) {
            if let Ok(c) = rusqlite::Connection::open(&self.0) {
                let _ = c.busy_timeout(std::time::Duration::from_secs(5));
                let _ = c.execute_batch("DROP TRIGGER IF EXISTS test_deny_access_log;");
            }
        }
    }

    store_ready().await;
    let _reset = FailOpenReset;
    let r5 = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-scratch/fhir-r5.sqlite");
    let _trigger_reset = TriggerReset(r5.clone());
    let block = |on: bool| {
        let c = rusqlite::Connection::open(&r5).expect("open r5 file");
        c.busy_timeout(std::time::Duration::from_secs(5))
            .expect("busy timeout");
        let sql = if on {
            "CREATE TRIGGER IF NOT EXISTS test_deny_access_log \
             BEFORE INSERT ON fhir_sqlite_access_log \
             BEGIN SELECT RAISE(ABORT, 'access log unavailable'); END;"
        } else {
            "DROP TRIGGER IF EXISTS test_deny_access_log;"
        };
        c.execute_batch(sql).expect("toggle trigger");
    };
    block(false);
    request(|request, _ctx| async move {
        let auth = bearer("dr-who");
        let res = request
            .put("/r5/Patient/undisclosed-1")
            .add_header("authorization", &auth)
            .json(&serde_json::json!({
                "resourceType": "Patient",
                "id": "undisclosed-1",
                "name": [{"family": "Unrecorded"}]
            }))
            .content_type(FHIR_JSON)
            .await;
        assert!(res.status_code().is_success(), "{}", res.text());
        let etag = res
            .headers()
            .get("etag")
            .expect("etag")
            .to_str()
            .expect("utf-8")
            .to_string();

        let del_put = request
            .put("/r5/Patient/undisclosed-del")
            .add_header("authorization", &auth)
            .json(&serde_json::json!({"resourceType": "Patient", "id": "undisclosed-del"}))
            .content_type(FHIR_JSON)
            .await;
        assert!(del_put.status_code().is_success(), "{}", del_put.text());
        let del = request
            .delete("/r5/Patient/undisclosed-del")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(del.status_code(), 204);

        for id in ["undisclosed-twin-1", "undisclosed-twin-2"] {
            let twin = request
                .put(&format!("/r5/Patient/{id}"))
                .add_header("authorization", &auth)
                .json(&serde_json::json!({
                    "resourceType": "Patient",
                    "id": id,
                    "name": [{"family": "Undisclosedtwin"}]
                }))
                .content_type(FHIR_JSON)
                .await;
            assert!(twin.status_code().is_success(), "{}", twin.text());
        }

        let kick = request
            .get("/r5/$export?_type=Patient")
            .add_header("authorization", &auth)
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(kick.status_code(), 202, "{}", kick.text());
        let status_url = kick
            .headers()
            .get("content-location")
            .expect("content-location")
            .to_str()
            .expect("utf-8")
            .to_string();
        let mut export_file_url = None;
        for _ in 0..100 {
            let poll = request
                .get(&status_url)
                .add_header("authorization", &auth)
                .await;
            if poll.status_code() == 200 {
                let manifest = body_of(&poll.text());
                export_file_url = manifest["output"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|o| o["type"] == "Patient"))
                    .and_then(|o| o["url"].as_str())
                    .map(str::to_string);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let export_file_url = export_file_url.expect("completed export Patient url");

        block(true);

        let assert_503 = |label: &str, res: &axum_test::TestResponse| {
            let text = res.text();
            assert_eq!(res.status_code(), 503, "{label}: {text}");
            assert!(
                res.maybe_header("retry-after").is_some_and(|v| v == "2"),
                "{label}: expected the store retry delay (SV2.4)"
            );
            assert!(
                !text.contains("Unrecorded"),
                "{label}: leaked content without disclosure log: {text}"
            );
            assert!(text.contains("PR12.5"), "{label}: missing PR12.5: {text}");
            let oo = body_of(&text);
            assert_eq!(oo["resourceType"], "OperationOutcome", "{label}: {text}");
            assert_eq!(oo["issue"][0]["code"], "transient", "{label}: {text}");
        };

        for (label, path, extra_hdr) in [
            ("read live", "/r5/Patient/undisclosed-1", None),
            (
                "read 304",
                "/r5/Patient/undisclosed-1",
                Some(("if-none-match", etag.as_str())),
            ),
            ("read 404", "/r5/Patient/undisclosed-missing", None),
            ("read 410", "/r5/Patient/undisclosed-del", None),
            ("vread", "/r5/Patient/undisclosed-1/_history/1", None),
            ("search", "/r5/Patient?family=Unrecorded", None),
            (
                "history instance",
                "/r5/Patient/undisclosed-1/_history",
                None,
            ),
            ("history type", "/r5/Patient/_history", None),
            ("history system", "/r5/_history", None),
            ("export file", export_file_url.as_str(), None),
        ] {
            let mut req = request.get(path).add_header("authorization", &auth);
            if let Some((k, v)) = extra_hdr {
                req = req.add_header(k, v);
            }
            let res = req.await;
            assert_503(label, &res);
        }

        let cond_create = request
            .post("/r5/Patient")
            .add_header("authorization", &auth)
            .add_header("if-none-exist", "_id=undisclosed-1")
            .text(r#"{"resourceType":"Patient","name":[{"family":"Other"}]}"#)
            .content_type(FHIR_JSON)
            .await;
        assert_503("conditional-create existing", &cond_create);

        // A `412` says that something is stored, so it is a disclosure too.
        let stale = "W/\"99\"";
        let refused = [
            (
                "update of another version",
                request
                    .put("/r5/Patient/undisclosed-1")
                    .add_header("if-match", stale)
                    .text(r#"{"resourceType":"Patient","id":"undisclosed-1"}"#)
                    .content_type(FHIR_JSON),
            ),
            (
                "delete of another version",
                request
                    .delete("/r5/Patient/undisclosed-1")
                    .add_header("if-match", stale),
            ),
            (
                "conditional create matching two",
                request
                    .post("/r5/Patient")
                    .add_header("if-none-exist", "family=Undisclosedtwin")
                    .text(r#"{"resourceType":"Patient"}"#)
                    .content_type(FHIR_JSON),
            ),
            (
                "conditional delete matching two",
                request.delete("/r5/Patient?family=Undisclosedtwin"),
            ),
        ];
        for (label, req) in refused {
            let res = req.add_header("authorization", &auth).await;
            assert_503(label, &res);
        }

        // Opt-out (`FHIR_AXUM_DISCLOSURE_FAIL_OPEN=true`) serves despite the
        // failed log, then flipping back to false fails closed again.
        fhir_axum::controllers::fhir::set_disclosure_fail_open(true);
        let open_read = request
            .get("/r5/Patient/undisclosed-1")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(open_read.status_code(), 200, "{}", open_read.text());
        assert!(open_read.text().contains("Unrecorded"));
        let open_search = request
            .get("/r5/Patient?family=Unrecorded")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(open_search.status_code(), 200, "{}", open_search.text());

        fhir_axum::controllers::fhir::set_disclosure_fail_open(false);
        let closed_again = request
            .get("/r5/Patient/undisclosed-1")
            .add_header("authorization", &auth)
            .await;
        assert_503("closed again", &closed_again);

        block(false);

        let res = request
            .get("/r5/Patient/undisclosed-1")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(
            res.status_code(),
            200,
            "served again once the log is writable"
        );
        let cancel = request
            .delete(&status_url)
            .add_header("authorization", &auth)
            .await;
        assert_eq!(cancel.status_code(), 202);
    })
    .await;
}

/// `V9.1`/`V9.3`: a resource missing a required element is refused with 422
/// and an OperationOutcome naming the element, and nothing is stored. It used
/// to be accepted (audit **F-111**). Shown to fail with the shredder's check
/// removed (201) and with `StoreFailure::Invalid` unmapped (500).
#[tokio::test]
#[serial]
async fn a_resource_missing_a_required_element_is_refused_by_name() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .put("/r5/Observation/no-code-1")
            .add_header("authorization", &bearer("dr-who"))
            .text(r#"{"resourceType":"Observation","id":"no-code-1","status":"final"}"#)
            .content_type(FHIR_JSON)
            .await;
        let (status, text) = (res.status_code(), res.text());
        assert_eq!(status, 422, "{text}");
        assert!(
            text.contains("OperationOutcome") && text.contains("code"),
            "{text}"
        );
        assert!(text.contains("V9.1"), "the refusal names its rule: {text}");
        let res = request
            .get("/r5/Observation/no-code-1")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 404, "nothing was stored");
    })
    .await;
}

/// `db:R4.6` (F-173): an id outside `[A-Za-z0-9\-\.]{1,64}` is refused on
/// `PUT` and nothing is stored. Each of these answered `201` before.
#[tokio::test]
#[serial]
async fn an_id_outside_the_fhir_id_production_is_refused() {
    store_ready().await;
    request(|request, _ctx| async move {
        for (path, id) in [
            ("a%2Fb", "a/b"),
            ("bad%20id", "bad id"),
            ("x_y", "x_y"),
            ("%C3%A9", "\u{e9}"),
        ] {
            let body = serde_json::json!({"resourceType": "Patient", "id": id}).to_string();
            let res = request
                .put(&format!("/r5/Patient/{path}"))
                .add_header("authorization", &bearer("dr-who"))
                .text(body)
                .content_type(FHIR_JSON)
                .await;
            let (status, text) = (res.status_code(), res.text());
            assert_eq!(status, 422, "{path}: {text}");
            assert!(text.contains("OperationOutcome"), "{path}: {text}");
            assert!(
                text.contains("R4.6"),
                "{path}: the refusal names its rule: {text}"
            );
            let res = request
                .get(&format!("/r5/Patient/{path}"))
                .add_header("authorization", &bearer("dr-who"))
                .await;
            assert_eq!(res.status_code(), 404, "{path}: nothing was stored");
        }
    })
    .await;
}

/// `V9.4` (F-172): a code outside a `required` value set is refused on
/// create and nothing is stored. `"gender": "banana"` answered `201` before.
#[tokio::test]
#[serial]
async fn a_code_outside_a_required_value_set_is_refused() {
    store_ready().await;
    request(|request, _ctx| async move {
        let body = serde_json::json!({"resourceType": "Patient", "gender": "banana"}).to_string();
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .text(body)
            .content_type(FHIR_JSON)
            .await;
        let (status, text) = (res.status_code(), res.text());
        assert_eq!(status, 422, "{text}");
        assert!(text.contains("OperationOutcome"), "{text}");
        assert!(text.contains("V9.4"), "the refusal names its rule: {text}");
        assert!(!text.contains("banana"), "the code is not echoed: {text}");
        assert!(
            res.maybe_header("location").is_none(),
            "nothing was created"
        );

        let body = serde_json::json!({"resourceType": "Patient", "gender": "female"}).to_string();
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .text(body)
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
    })
    .await;
}

/// Read the disclosure count straight from the store, not over HTTP: the point
/// is that the *service* recorded something, so asking the service would be
/// circular.
async fn disclosure_count() -> i64 {
    fhir_axum::store::versions()
        .expect("store mounted")
        .get("r5")
        .expect("r5 mounted")
        .access_log_len()
        .await
        .expect("access log")
}

/// The disclosure log's rows for one resource, newest first: what answers "who
/// looked at this patient".
async fn disclosed(rtype: &str, id: &str) -> Vec<fhir_sqlite_store::AccessRecord> {
    let store = fhir_axum::store::versions()
        .expect("store mounted")
        .get("r5")
        .expect("r5 mounted");
    let fhir_axum::store::AnyStore::Sqlite(sqlite) = store else {
        panic!("this suite runs on SQLite");
    };
    sqlite.access_log_for(rtype, id).await.expect("access log")
}

/// `SV3.12`: every resource that a list response returns has a row of its own
/// in the disclosure log, beside the row for the request.
#[tokio::test]
#[serial]
async fn every_resource_in_a_list_response_is_disclosed_by_id() {
    store_ready().await;
    request(|request, _ctx| async move {
        let auth = bearer("dr-list");
        for (path, body) in [
            (
                "/r5/Organization/seen-org",
                serde_json::json!({"resourceType": "Organization", "id": "seen-org",
                                   "name": "Seen"}),
            ),
            (
                "/r5/Patient/seen-1",
                serde_json::json!({"resourceType": "Patient", "id": "seen-1",
                    "name": [{"family": "Seenfamily"}],
                    "managingOrganization": {"reference": "Organization/seen-org"}}),
            ),
            (
                "/r5/Patient/seen-2",
                serde_json::json!({"resourceType": "Patient", "id": "seen-2",
                    "name": [{"family": "Seenfamily"}],
                    "managingOrganization": {"reference": "Organization/seen-org"}}),
            ),
        ] {
            let res = request
                .put(path)
                .add_header("authorization", &auth)
                .json(&body)
                .content_type(FHIR_JSON)
                .await;
            assert!(res.status_code().is_success(), "{}", res.text());
        }
        let count_of = |rows: &[fhir_sqlite_store::AccessRecord], interaction: &str| {
            rows.iter()
                .filter(|r| r.interaction == interaction && r.audit.actor == "dr-list")
                .count()
        };
        let get = |path: &'static str| {
            let request = &request;
            let auth = auth.clone();
            async move {
                let res = request.get(path).add_header("authorization", &auth).await;
                assert_eq!(res.status_code(), 200, "{path}: {}", res.text());
                res
            }
        };

        // A search: one row for the request, and one for each match.
        let before = disclosure_count().await;
        get("/r5/Patient?family=Seenfamily").await;
        assert_eq!(disclosure_count().await, before + 3);
        for id in ["seen-1", "seen-2"] {
            let rows = disclosed("Patient", id).await;
            assert_eq!(count_of(&rows, "search"), 1, "{id}");
            assert_eq!(rows[0].version_id, Some(1), "{id}");
            assert_eq!(rows[0].outcome, "ok");
        }

        // Included and reverse-included resources are reads too.
        get("/r5/Patient?_id=seen-1&_include=Patient:organization").await;
        assert_eq!(
            count_of(&disclosed("Organization", "seen-org").await, "search"),
            1
        );
        get("/r5/Organization?_id=seen-org&_revinclude=Patient:organization").await;
        assert_eq!(
            count_of(&disclosed("Organization", "seen-org").await, "search"),
            2
        );
        assert_eq!(count_of(&disclosed("Patient", "seen-2").await, "search"), 2);

        // Type and system history name each resource once.
        get("/r5/Patient/_history?_count=2").await;
        assert_eq!(
            count_of(&disclosed("Patient", "seen-2").await, "history"),
            1
        );
        get("/r5/_history?_count=3").await;
        assert_eq!(
            count_of(&disclosed("Organization", "seen-org").await, "history"),
            1
        );
        assert_eq!(
            count_of(&disclosed("Patient", "seen-2").await, "history"),
            2
        );

        // And so does a fetch of an export file.
        let kick = request
            .get("/r5/$export?_type=Organization")
            .add_header("authorization", &auth)
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(kick.status_code(), 202, "{}", kick.text());
        let status = kick.headers()["content-location"].to_str().expect("text");
        let status = status[status.find("/r5/").expect("path")..].to_string();
        let mut file = None;
        for _ in 0..500 {
            let res = request
                .get(&status)
                .add_header("authorization", &auth)
                .await;
            if res.status_code() == 200 {
                let manifest = body_of(&res.text());
                let url = manifest["output"][0]["url"].as_str().expect("url");
                file = Some(url[url.find("/r5/").expect("path")..].to_string());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let file = file.expect("the export completes");
        let res = request.get(&file).add_header("authorization", &auth).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains("\"seen-org\""), "{}", res.text());
        let rows = disclosed("Organization", "seen-org").await;
        assert_eq!(count_of(&rows, "export"), 1);
    })
    .await;
}

/// The property Option 2 exists for: there is no way in.
///
/// Mutation-verified (`T11.10`) — restoring any header fallback in
/// `auth::audit_from` makes the first two assertions pass with `201`/`200`,
/// which is exactly the silent-downgrade this design removes.
#[tokio::test]
#[serial]
async fn a_write_without_a_token_is_refused() {
    store_ready().await;
    request(|request, _ctx| async move {
        // No Authorization header at all.
        let res = request
            .post("/r5/Observation")
            .json(
                &serde_json::json!({"resourceType": "Observation", "status": "final",
                "code": {"text": "unauthenticated attempt"}}),
            )
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            401,
            "a write with no token must be refused"
        );
        assert_eq!(
            res.headers()
                .get("www-authenticate")
                .map(|v| v.to_str().unwrap()),
            Some("Bearer"),
            "a 401 must say how to authenticate"
        );

        // A syntactically valid token signed by somebody else.
        use pasetors::claims::Claims;
        use pasetors::keys::Generate;
        let attacker =
            pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate().expect("kp");
        let mut claims = Claims::new().expect("claims");
        claims.subject("dr-who").expect("sub");
        let forged = pasetors::version4::PublicToken::sign(
            &attacker.secret,
            &claims.to_string().expect("claims json"),
            None,
            None,
        )
        .expect("sign");
        let res = request
            .post("/r5/Observation")
            .add_header("authorization", &format!("Bearer {forged}"))
            .json(
                &serde_json::json!({"resourceType": "Observation", "status": "final",
                "code": {"text": "forged attribution"}}),
            )
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            401,
            "a token from an unknown issuer must not attribute a write"
        );

        // And the old header buys nothing.
        let res = request
            .post("/r5/Observation")
            .add_header("x-fhir-axum-principal", "dr-who")
            .json(
                &serde_json::json!({"resourceType": "Observation", "status": "final",
                "code": {"text": "header attempt"}}),
            )
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            401,
            "the removed header must not be honoured"
        );
    })
    .await;
}

/// SV2.6 + SV2.3 + SV3.2 + SV3.8: a rejected credential is a `401` that carries
/// an `OperationOutcome` as `application/fhir+json`, like every other error —
/// not a bare text body — and it never echoes the token the caller sent
/// (SV2.7). A client written against FHIR parses error bodies as FHIR.
///
/// One case per way SV3.2 says a token can be bad (missing, malformed,
/// tampered, expired) plus SV3.8's token without a `sub`, each on a write and
/// an export route, since each calls `audit_from` independently.
#[tokio::test]
#[serial]
async fn every_rejected_credential_is_a_401_operation_outcome() {
    use pasetors::claims::Claims;
    store_ready().await;

    let sign = |claims: &Claims| {
        pasetors::version4::PublicToken::sign(
            &issuer().secret,
            &claims.to_string().expect("claims json"),
            None,
            None,
        )
        .expect("sign test token")
    };

    let expired = {
        let mut c = Claims::new().expect("claims");
        c.subject("dr-who").expect("sub");
        c.expiration("2000-01-01T00:00:00+00:00").expect("exp");
        sign(&c)
    };
    let no_subject = sign(&Claims::new().expect("claims"));
    let tampered = {
        let good = bearer("dr-who");
        // Flip one character inside the signed payload.
        let mut bytes = good.into_bytes();
        let i = "Bearer v4.public.".len() + 10;
        bytes[i] = if bytes[i] == b'A' { b'B' } else { b'A' };
        String::from_utf8(bytes).expect("ascii")
    };

    // (label, Authorization header value or None for no header)
    let cases: Vec<(&str, Option<String>)> = vec![
        ("no header", None),
        (
            "malformed token",
            Some("Bearer v4.public.not-a-token".into()),
        ),
        ("not a bearer scheme", Some("Basic dXNlcjpwYXNz".into())),
        ("tampered payload", Some(tampered)),
        ("expired", Some(format!("Bearer {expired}"))),
        ("no sub claim", Some(format!("Bearer {no_subject}"))),
    ];

    request(|request, _ctx| async move {
        for (label, header) in &cases {
            for route in [
                "POST /r5/Observation",
                "GET /r5/$export",
                "GET /r5/metadata",
                "GET /r5/Patient/x",
                "GET /r5/$export-status/x",
            ] {
                let (method, path) = route.split_once(' ').expect("route");
                let mut req = if method == "POST" {
                    request
                        .post(path)
                        .json(
                            &serde_json::json!({"resourceType": "Observation", "status": "final"}),
                        )
                        .content_type(FHIR_JSON)
                } else {
                    request.get(path).add_header("prefer", "respond-async")
                };
                if let Some(h) = header {
                    req = req.add_header("authorization", h);
                }
                let res = req.await;
                let ctx = format!("{label} on {route}");

                assert_eq!(res.status_code(), 401, "{ctx}: status");
                assert_eq!(
                    res.headers()
                        .get("www-authenticate")
                        .map(|v| v.to_str().unwrap()),
                    Some("Bearer"),
                    "{ctx}: www-authenticate"
                );
                let content_type = res
                    .headers()
                    .get("content-type")
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default();
                assert!(
                    content_type.starts_with(FHIR_JSON),
                    "{ctx}: SV2.3 content type was {content_type:?}"
                );
                let text = res.text();
                let body = body_of(&text);
                assert_eq!(
                    body["resourceType"], "OperationOutcome",
                    "{ctx}: SV2.6 body was {text}"
                );
                assert_eq!(body["issue"][0]["code"], "login", "{ctx}: issue code");
                if let Some(h) = header {
                    if let Some((_, token)) = h.split_once(' ') {
                        assert!(
                            !text.contains(token),
                            "{ctx}: SV2.7 the response echoed the credential"
                        );
                    }
                }
            }
        }
    })
    .await;
}

/// SV2.14: `If-None-Exist` conditional create — all four outcomes the spec
/// table names. The store makes search-then-create indivisible; these assert
/// the HTTP layer preserves each verdict rather than flattening them.
#[tokio::test]
#[serial]
async fn conditional_create_serves_all_four_outcomes() {
    store_ready().await;
    request(|request, _ctx| async move {
        let patient = |family: &str| {
            serde_json::json!({
                "resourceType": "Patient",
                "identifier": [{ "system": "urn:cc", "value": "one" }],
                "name": [{ "family": family }]
            })
        };

        // No match: created, exactly like a plain POST.
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-none-exist", "identifier=urn:cc|one")
            .json(&patient("First"))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            201,
            "no match must create: {}",
            res.text()
        );
        let first_id = res
            .headers()
            .get("location")
            .expect("Location header")
            .to_str()
            .expect("utf-8")
            .rsplit('/')
            .nth(2)
            .expect("id")
            .to_string();

        // Exactly one match: the existing resource comes back unchanged —
        // same id, still version 1, and the submitted body is NOT written.
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-none-exist", "identifier=urn:cc|one")
            .json(&patient("Second"))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            200,
            "one match must return it: {}",
            res.text()
        );
        let body = body_of(&res.text());
        assert_eq!(body["id"], serde_json::json!(first_id));
        assert_eq!(
            body["meta"]["versionId"], "1",
            "the match must be unchanged"
        );
        assert_eq!(
            body["name"][0]["family"], "First",
            "the submitted body must not overwrite the match"
        );

        // A second resource with the same identifier (plain POST bypasses the
        // precondition), then the same conditional create: ambiguous, 412.
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .json(&patient("Rival"))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 201);
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-none-exist", "identifier=urn:cc|one")
            .json(&patient("Third"))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            412,
            "more than one match must refuse: {}",
            res.text()
        );
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "OperationOutcome");

        // Present-but-empty is an error, never an unconditional create
        // (SV2.14): dropping the precondition silently is the duplicate the
        // header exists to prevent.
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("if-none-exist", "   ")
            .json(&patient("Fourth"))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(
            res.status_code(),
            400,
            "an unreadable precondition must be refused: {}",
            res.text()
        );
    })
    .await;
}

/// SV2.9/SV2.14: the CapabilityStatement declares conditional create, so a
/// conformance-driven client discovers it rather than trying it.
#[tokio::test]
#[serial]
async fn metadata_declares_conditional_create() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let resources = body["rest"][0]["resource"]
            .as_array()
            .expect("rest.resource array");
        assert!(!resources.is_empty());
        assert!(
            resources
                .iter()
                .all(|r| r["conditionalCreate"] == serde_json::json!(true)),
            "every resource type must declare conditionalCreate (SV2.14)"
        );
    })
    .await;
}

/// SV2.19: `DELETE /{version}/{rtype}?params` conditional delete — all three
/// outcomes the spec table names, plus the no-criteria refusal. No-match and
/// single-match both answer `204`: deletion is idempotent, the same rule
/// instance-level delete rests on.
#[tokio::test]
#[serial]
async fn conditional_delete_serves_all_outcomes() {
    store_ready().await;
    request(|request, _ctx| async move {
        let patient = |family: &str| {
            serde_json::json!({
                "resourceType": "Patient",
                "identifier": [{ "system": "urn:cd", "value": "one" }],
                "name": [{ "family": family }]
            })
        };

        // No match: still 204, per SV2.19 — a criteria set matching nothing
        // has already reached the end state a matching delete would produce.
        let res = request
            .delete("/r5/Patient?identifier=urn:cd|one")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            res.status_code(),
            204,
            "no match must be idempotent, not an error: {}",
            res.text()
        );

        // Exactly one match: deleted, 204, and a subsequent read is 410 —
        // the delete actually happened, not merely "reported success".
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .json(&patient("First"))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 201);
        let id = res
            .headers()
            .get("location")
            .expect("Location header")
            .to_str()
            .expect("utf-8")
            .rsplit('/')
            .nth(2)
            .expect("id")
            .to_string();
        let res = request
            .delete("/r5/Patient?identifier=urn:cd|one")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            res.status_code(),
            204,
            "one match must delete it: {}",
            res.text()
        );
        let res = request
            .get(&format!("/r5/Patient/{id}"))
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            res.status_code(),
            410,
            "the match must actually be gone, not just reported deleted"
        );

        // Two resources sharing the criteria: ambiguous, 412 — the same
        // status and reason shape SV2.14's conditional create uses for its
        // own "more than one match" case.
        for family in ["Second", "Third"] {
            let res = request
                .post("/r5/Patient")
                .add_header("authorization", &bearer("dr-who"))
                .json(&patient(family))
                .content_type(FHIR_JSON)
                .await;
            assert_eq!(res.status_code(), 201);
        }
        let res = request
            .delete("/r5/Patient?identifier=urn:cd|one")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            res.status_code(),
            412,
            "more than one match must refuse rather than delete either: {}",
            res.text()
        );
        let body = body_of(&res.text());
        assert_eq!(body["resourceType"], "OperationOutcome");

        // No criteria at all: refused outright (SV2.19) rather than treated
        // as "delete the type's one resource, if there happens to be one" —
        // silently allowing that turns a missing query parameter into a
        // request that deletes an entire type.
        let res = request
            .delete("/r5/Patient")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(
            res.status_code(),
            400,
            "criteria-less conditional delete must be refused: {}",
            res.text()
        );
    })
    .await;
}

/// SV2.9/SV2.19: the CapabilityStatement declares conditional delete, so a
/// conformance-driven client discovers it rather than trying it.
#[tokio::test]
#[serial]
async fn metadata_declares_conditional_delete() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let resources = body["rest"][0]["resource"]
            .as_array()
            .expect("rest.resource array");
        assert!(!resources.is_empty());
        assert!(
            resources
                .iter()
                .all(|r| r["conditionalDelete"] == serde_json::json!("single")),
            "every resource type must declare conditionalDelete (SV2.19)"
        );
    })
    .await;
}

/// SV2.15: the Bulk Data `$export` async slice, end to end — kick-off, poll,
/// manifest, NDJSON fetch (disclosure-logged), cancel/cleanup.
#[tokio::test]
#[serial]
async fn export_serves_the_async_bulk_data_contract() {
    store_ready().await;
    request(|request, _ctx| async move {
        // Two patients this test can recognise among whatever earlier tests
        // created; the manifest count is asserted against the file, exactly.
        for family in ["ExportOne", "ExportTwo"] {
            let res = request
                .post("/r5/Patient")
                .add_header("authorization", &bearer("dr-who"))
                .json(&serde_json::json!({
                    "resourceType": "Patient",
                    "name": [{ "family": family }]
                }))
                .content_type(FHIR_JSON)
                .await;
            assert_eq!(res.status_code(), 201);
        }

        // Kick-off: 202 + Content-Location, per the Bulk Data contract.
        let kickoff = "/r5/$export?_type=Patient&_type=Patient";
        let res = request
            .get(kickoff)
            .add_header("authorization", &bearer("dr-who"))
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(res.status_code(), 202, "{}", res.text());
        let status_url = res
            .headers()
            .get("content-location")
            .expect("Content-Location")
            .to_str()
            .expect("utf-8")
            .to_string();

        // Poll until complete. 202 + X-Progress while running, 200 + manifest
        // when done; the in-process worker finishes in well under a second.
        let mut manifest = None;
        for _ in 0..100 {
            let res = request
                .get(&status_url)
                .add_header("authorization", &bearer("dr-who"))
                .await;
            match res.status_code().as_u16() {
                202 => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                200 => {
                    manifest = Some(body_of(&res.text()));
                    break;
                }
                other => panic!("unexpected export status {other}: {}", res.text()),
            }
        }
        let manifest = manifest.expect("the export should complete");
        // The whole address: the public base, then what was asked (SV2.15).
        let asked = manifest["request"].as_str().expect("request");
        assert!(asked.starts_with("http://"), "{asked}");
        assert!(asked.ends_with(kickoff), "{asked}");
        assert_eq!(manifest["requiresAccessToken"], true);
        let output = manifest["output"].as_array().expect("output array");
        let patient_output = output
            .iter()
            .find(|o| o["type"] == "Patient")
            .expect("a Patient output");
        let count = patient_output["count"].as_u64().expect("count");
        assert!(
            count >= 2,
            "at least the two patients created above: {count}"
        );
        assert_eq!(output.len(), 1, "expected one Patient file: {output:?}");

        // Fetch the NDJSON. Every line parses, is a Patient, and the line
        // count equals the manifest count — the manifest is a promise.
        let file_url = patient_output["url"].as_str().expect("url");
        let res = request
            .get(file_url)
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let lines: Vec<serde_json::Value> = res
            .text()
            .lines()
            .map(|l| serde_json::from_str(l).expect("NDJSON line"))
            .collect();
        assert_eq!(
            lines.len() as u64,
            count,
            "manifest count must match the file"
        );
        assert!(lines.iter().all(|l| l["resourceType"] == "Patient"));

        // DELETE cancels/cleans; afterwards the job and its files are gone.
        let res = request
            .delete(&status_url)
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 202);
        let res = request
            .get(&status_url)
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 404, "a deleted job is gone");
        let res = request
            .get(file_url)
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 404, "its files are gone too");
    })
    .await;
}

/// SV2.15: the kick-off is strict — auth first, the async preference is
/// required, and unsupported parameters are refused by name, never ignored.
#[tokio::test]
#[serial]
async fn export_kickoff_refuses_rather_than_ignores() {
    store_ready().await;
    request(|request, _ctx| async move {
        // No token: 401 before anything else happens.
        let res = request
            .get("/r5/$export")
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(res.status_code(), 401);

        // No `Prefer: respond-async`: refused, naming the header.
        let res = request
            .get("/r5/$export")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("respond-async"), "{}", res.text());

        // `_since` is not supported in this slice: refused by name, because
        // silently ignoring a filter returns more than was asked (SV2.13).
        let res = request
            .get("/r5/$export?_since=2024-01-01T00:00:00Z")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("_since"), "{}", res.text());

        // An unknown `_type` value is refused, naming the parameter and not
        // repeating the value (SV2.7).
        let res = request
            .get("/r5/$export?_type=NotAResource")
            .add_header("authorization", &bearer("dr-who"))
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("_type"), "{}", res.text());
        assert!(!res.text().contains("NotAResource"), "{}", res.text());

        for query in [
            "_type=",
            "_type=%20",
            "_type=Patient,,Observation",
            "_type=Patient&_type=",
        ] {
            let res = request
                .get(&format!("/r5/$export?{query}"))
                .add_header("authorization", &bearer("dr-who"))
                .add_header("prefer", "respond-async")
                .await;
            assert_eq!(res.status_code(), 400, "{query}");
            let outcome = body_of(&res.text());
            assert_eq!(outcome["resourceType"], "OperationOutcome");
            assert_eq!(outcome["issue"][0]["code"], "invalid");
            assert!(outcome["issue"][0]["diagnostics"]
                .as_str()
                .unwrap()
                .contains("_type"));
        }
    })
    .await;
}

/// SV2.9/SV2.15: the CapabilityStatement declares the export operation.
#[tokio::test]
#[serial]
async fn metadata_declares_the_export_operation() {
    store_ready().await;
    request(|request, _ctx| async move {
        let body = body_of(
            &request
                .get("/r5/metadata")
                .add_header("authorization", &bearer("dr-who"))
                .await
                .text(),
        );
        let ops = body["rest"][0]["operation"].as_array().expect("operations");
        assert!(
            ops.iter().any(|o| o["name"] == "export"),
            "the $export operation must be declared: {ops:?}"
        );
    })
    .await;
}

/// SV2.7: a refusal names what was wrong and never repeats the value sent.
#[tokio::test]
#[serial]
async fn refusals_never_repeat_a_submitted_value() {
    const MARK: &str = "zzmarkzz";
    store_ready().await;
    request(|request, _ctx| async move {
        let auth = bearer("dr-who");
        let mut echoed = Vec::new();
        let mut check = |what: String, status: u16, body: String| {
            assert!(status >= 400, "{what} must refuse, got {status}: {body}");
            if body.contains(MARK) || body.contains("987654") {
                echoed.push(format!("{what}: {body}"));
            }
        };
        for path in [
            "/zzmarkzz/Patient/x",
            "/r5/zzmarkzz/x",
            "/r5/zzmarkzz/x/_history/1",
            "/r5/zzmarkzz/x/_history",
            "/r5/zzmarkzz/_history",
            "/r5/zzmarkzz",
            "/r5/Patient/zzmarkzz",
            "/r5/Patient/zzmarkzz/_history/1",
            "/r5/Patient/p1/_history/zzmarkzz",
            "/r5/Patient/zzmarkzz/_history",
            "/r5/Patient?_count=zzmarkzz",
            "/r5/Patient?_offset=zzmarkzz",
            "/r5/Patient?_total=zzmarkzz",
            "/r5/Patient?_include=zzmarkzz",
            "/r5/Patient?_include=zzmarkzz:link",
            "/r5/Patient?_include=Patient:zzmarkzz",
            "/r5/Patient?_include=Patient:general-practitioner:zzmarkzz",
            "/r5/Patient?_include=Patient:link:iterate:zzmarkzz",
            "/r5/Patient?_revinclude=zzmarkzz:subject",
            "/r5/Patient?_revinclude=Observation:subject:zzmarkzz",
            "/r5/Patient?birthdate=zzmarkzz",
            "/r5/Patient?_lastUpdated=zzmarkzz",
            "/r5/Observation?value-quantity=zzmarkzz",
            "/r5/_history?_since=zzmarkzz",
            "/r5/_history?_count=zzmarkzz",
        ] {
            let res = request.get(path).add_header("authorization", &auth).await;
            check(
                format!("GET {path}"),
                res.status_code().as_u16(),
                res.text(),
            );
        }
        let res = request
            .get("/r5/$export?_type=zzmarkzz")
            .add_header("authorization", &auth)
            .add_header("prefer", "respond-async")
            .await;
        check(
            "$export _type".into(),
            res.status_code().as_u16(),
            res.text(),
        );

        for (path, body) in [
            ("/r5/Patient", r#"{"resourceType":"zzmarkzz"}"#),
            ("/r5/zzmarkzz", r#"{"resourceType":"zzmarkzz"}"#),
            (
                "/r5/Patient",
                r#"{"$serde_json::private::Number":"zzmarkzz"}"#,
            ),
            ("/r5", r#"{"$serde_json::private::Number":"zzmarkzz"}"#),
            (
                "/r5/Patient",
                r#"{"resourceType":"Patient","birthDate":"zzmarkzz"}"#,
            ),
            (
                "/r5/Patient",
                r#"{"resourceType":"Patient","active":"zzmarkzz"}"#,
            ),
            (
                "/r5/Patient",
                r#"{"resourceType":"Patient","multipleBirthInteger":"zzmarkzz"}"#,
            ),
            (
                "/r5/Observation",
                r#"{"resourceType":"Observation","status":"final","code":{"text":"x"},"valueQuantity":{"value":"zzmarkzz"}}"#,
            ),
            ("/r5", r#"{"resourceType":"Bundle","type":"zzmarkzz"}"#),
        ] {
            let res = request
                .post(path)
                .add_header("authorization", &auth)
                .text(body)
                .content_type(FHIR_JSON)
                .await;
            check(
                format!("POST {path} {body}"),
                res.status_code().as_u16(),
                res.text(),
            );
        }
        for hdr in ["zzmarkzz", "birthdate=zzmarkzz"] {
            let res = request
                .post("/r5/Patient")
                .add_header("authorization", &auth)
                .add_header("if-none-exist", hdr)
                .text(r#"{"resourceType":"Patient"}"#)
                .content_type(FHIR_JSON)
                .await;
            check(
                format!("POST If-None-Exist {hdr}"),
                res.status_code().as_u16(),
                res.text(),
            );
        }
        for (what, if_match, body) in [
            (
                "body id",
                None,
                r#"{"resourceType":"Patient","id":"zzmarkzz"}"#,
            ),
            (
                "If-Match",
                Some("zzmarkzz"),
                r#"{"resourceType":"Patient","id":"echo"}"#,
            ),
            (
                "stale",
                Some("W/\"987654\""),
                r#"{"resourceType":"Patient","id":"echo"}"#,
            ),
        ] {
            let mut req = request
                .put("/r5/Patient/echo")
                .add_header("authorization", &auth)
                .text(body)
                .content_type(FHIR_JSON);
            if let Some(v) = if_match {
                req = req.add_header("if-match", v);
            }
            let res = req.await;
            check(
                format!("PUT {what}"),
                res.status_code().as_u16(),
                res.text(),
            );
        }
        let res = request
            .put("/r5/zzmarkzz/x")
            .add_header("authorization", &auth)
            .text(r#"{"resourceType":"zzmarkzz","id":"x"}"#)
            .content_type(FHIR_JSON)
            .await;
        check(
            "PUT /r5/zzmarkzz/x".into(),
            res.status_code().as_u16(),
            res.text(),
        );
        for path in ["/r5/zzmarkzz/x", "/r5/zzmarkzz?family=zzmarkzz"] {
            let res = request
                .delete(path)
                .add_header("authorization", &auth)
                .await;
            check(
                format!("DELETE {path}"),
                res.status_code().as_u16(),
                res.text(),
            );
        }

        // A deleted resource: gone, without repeating its id.
        let put = request
            .put("/r5/Patient/zzmarkzz-gone")
            .add_header("authorization", &auth)
            .text(r#"{"resourceType":"Patient","id":"zzmarkzz-gone"}"#)
            .content_type(FHIR_JSON)
            .await;
        assert!(put.status_code().is_success(), "{}", put.text());
        let del = request
            .delete("/r5/Patient/zzmarkzz-gone")
            .add_header("authorization", &auth)
            .await;
        assert!(del.status_code().is_success(), "{}", del.text());
        for path in [
            "/r5/Patient/zzmarkzz-gone",
            "/r5/Patient/zzmarkzz-gone/_history/2",
        ] {
            let res = request.get(path).add_header("authorization", &auth).await;
            check(
                format!("GET {path}"),
                res.status_code().as_u16(),
                res.text(),
            );
        }

        assert!(echoed.is_empty(), "echoed:\n{}", echoed.join("\n"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn appointment_search_checks_each_requested_period() {
    store_ready().await;
    request(|request, _ctx| async move {
        super::backend_contract::requested_period(&request, &bearer("dr-who")).await;
    })
    .await;
}

/// Clinical safety: `Observation?patient=…` keeps the target type restriction
/// (`Patient` vs `Group`) for both bare ids and `Type/id`, and unsupported
/// search modifiers (`:not`, `:missing`, `:above`, `:exact` on non-strings, etc.)
/// refuse with `400` `OperationOutcome` rather than silently broadening results.
#[tokio::test]
#[serial]
async fn patient_reference_type_and_unsupported_modifiers_are_enforced_over_http() {
    store_ready().await;
    request(|request, _ctx| async move {
        super::backend_contract::references_and_modifiers(&request, &bearer("dr-who")).await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn numeric_search_uses_the_precision_in_the_query() {
    store_ready().await;
    request(|request, _ctx| async move {
        super::backend_contract::numeric_precision(&request, &bearer("dr-who")).await;
    })
    .await;
}

fn search_ty_code(ty: fhir_sqlite_map::model::SearchTy) -> &'static str {
    use fhir_sqlite_map::model::SearchTy;
    match ty {
        SearchTy::Number => "number",
        SearchTy::Date => "date",
        SearchTy::String => "string",
        SearchTy::Token => "token",
        SearchTy::Reference => "reference",
        SearchTy::Composite => "composite",
        SearchTy::Quantity => "quantity",
        SearchTy::Uri => "uri",
        SearchTy::Special => "special",
    }
}

/// SV2.9 / SV2.13 / SV2.22: `/metadata` declares `conditionalRead: "not-match"`
/// and every compiled `searchParam` (plus `_id` and `_lastUpdated`), while
/// omitting deferred parameters with zero targets that the store refuses.
#[tokio::test]
#[serial]
async fn metadata_declares_compiled_search_params_and_conditional_read() {
    store_ready().await;
    request(|request, _ctx| async move {
        let auth = bearer("dr-who");
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", &auth)
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let patient = body["rest"][0]["resource"]
            .as_array()
            .expect("resource array")
            .iter()
            .find(|r| r["type"] == "Patient")
            .expect("Patient resource entry");

        assert_eq!(patient["conditionalRead"], "not-match");

        let declared: std::collections::BTreeMap<&str, &str> = patient["searchParam"]
            .as_array()
            .expect("Patient searchParam array")
            .iter()
            .map(|p| {
                (
                    p["name"].as_str().expect("searchParam.name"),
                    p["type"].as_str().expect("searchParam.type"),
                )
            })
            .collect();

        for (code, expected_ty) in [
            ("_id", "token"),
            ("_lastUpdated", "date"),
            ("family", "string"),
            ("birthdate", "date"),
            ("identifier", "token"),
            ("general-practitioner", "reference"),
        ] {
            assert_eq!(
                declared.get(code).copied(),
                Some(expected_ty),
                "Patient.searchParam missing {code}:{expected_ty}"
            );
        }

        let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
        let bytes = std::fs::read(assets.join("fhir-sqlite-relmap-r5.json.gz")).expect("r5 asset");
        let map = fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect("decode r5 map");

        // Every Patient parameter is compiled; Observation still has deferred
        // composite ones, so there is something to probe.
        let mut deferred = Vec::new();
        for rtype in ["Patient", "Observation"] {
            let entry = body["rest"][0]["resource"]
                .as_array()
                .expect("resource array")
                .iter()
                .find(|r| r["type"] == rtype)
                .expect("resource entry");
            let declared: std::collections::BTreeMap<&str, &str> = entry["searchParam"]
                .as_array()
                .expect("searchParam array")
                .iter()
                .map(|p| {
                    (
                        p["name"].as_str().expect("searchParam.name"),
                        p["type"].as_str().expect("searchParam.type"),
                    )
                })
                .collect();
            for def in &map.resources.get(rtype).expect("type in RelMap").search {
                if def.targets.is_empty() {
                    assert!(
                        !declared.contains_key(def.code.as_str()),
                        "deferred parameter {} must not be declared",
                        def.code
                    );
                    deferred.push((rtype, def.code.clone()));
                } else {
                    assert_eq!(
                        declared.get(def.code.as_str()).copied(),
                        Some(search_ty_code(def.ty)),
                        "declared searchParam type mismatch for {}",
                        def.code
                    );
                }
            }
        }
        assert!(
            !deferred.is_empty(),
            "expected deferred parameters to probe"
        );

        for (rtype, code) in deferred {
            let res = request
                .get(&format!("/r5/{rtype}?{code}=probe"))
                .add_header("authorization", &auth)
                .await;
            assert_eq!(
                res.status_code(),
                400,
                "undeclared deferred parameter {code} should refuse 400"
            );
            let oo = body_of(&res.text());
            assert_eq!(oo["issue"][0]["code"], "not-supported");
        }
        for path in [
            "/r5/Patient?_id=probe",
            "/r5/Patient?_lastUpdated=ge2026-01-01",
            "/r5/Patient?family=probe",
        ] {
            let res = request.get(path).add_header("authorization", &auth).await;
            assert_eq!(res.status_code(), 200, "{path}: {}", res.text());
        }
    })
    .await;
}

/// U11a / `tasks.md`: hold `doc/fhir-feature-support.md` to what `/metadata`
/// declares so the prose summary and the running CapabilityStatement cannot
/// drift silently apart.
#[tokio::test]
#[serial]
async fn metadata_and_feature_support_doc_agree() {
    store_ready().await;
    let doc_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../doc/fhir-feature-support.md");
    let md = std::fs::read_to_string(&doc_path).expect("read doc/fhir-feature-support.md");

    let mut sections: std::collections::BTreeMap<String, Vec<Vec<String>>> =
        std::collections::BTreeMap::new();
    let mut heading = String::new();
    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            heading = trimmed.trim_start_matches('#').trim().to_string();
            continue;
        }
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells: Vec<String> = trimmed
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect();
        let is_sep = cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':')));
        if is_sep {
            continue;
        }
        sections.entry(heading.clone()).or_default().push(cells);
    }

    let row_status = |section: &str, needle: &str, col: usize| -> String {
        let rows = sections
            .get(section)
            .unwrap_or_else(|| panic!("missing section {section:?}"));
        let row = rows
            .iter()
            .find(|cols| cols.first().is_some_and(|c| c.contains(needle)))
            .unwrap_or_else(|| panic!("missing row {needle:?} in {section:?}"));
        row.get(col)
            .unwrap_or_else(|| panic!("missing column {col} for {needle:?}"))
            .clone()
    };

    request(|request, _ctx| async move {
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", &bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
        let body = body_of(&res.text());
        let resources = body["rest"][0]["resource"]
            .as_array()
            .expect("resource array");
        let patient = resources
            .iter()
            .find(|r| r["type"] == "Patient")
            .expect("Patient entry");
        let interactions: std::collections::BTreeSet<&str> = patient["interaction"]
            .as_array()
            .expect("Patient interactions")
            .iter()
            .filter_map(|i| i["code"].as_str())
            .collect();
        let sys_interactions: std::collections::BTreeSet<&str> = body["rest"][0]["interaction"]
            .as_array()
            .expect("rest interactions")
            .iter()
            .filter_map(|i| i["code"].as_str())
            .collect();
        let sys_ops: std::collections::BTreeSet<&str> = body["rest"][0]["operation"]
            .as_array()
            .expect("rest operations")
            .iter()
            .filter_map(|o| o["name"].as_str())
            .collect();
        let res_ops: std::collections::BTreeSet<(&str, &str)> = resources
            .iter()
            .flat_map(|r| {
                let rtype = r["type"].as_str().unwrap_or_default();
                r["operation"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(move |o| Some((rtype, o["name"].as_str()?)))
            })
            .collect();
        let search_types: std::collections::BTreeSet<&str> = resources
            .iter()
            .flat_map(|r| {
                r["searchParam"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["type"].as_str())
            })
            .collect();

        // 1. Supported FHIR versions table matches bundled maps.
        let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
        for (label, asset) in [
            ("R3 (`r3`)", "fhir-sqlite-relmap-r3.json.gz"),
            ("R4 (`r4`)", "fhir-sqlite-relmap-r4.json.gz"),
            ("R5 (`r5`)", "fhir-sqlite-relmap-r5.json.gz"),
        ] {
            assert_eq!(row_status("FHIR versions", label, 3), "•", "{label}");
            let bytes = std::fs::read(assets.join(asset)).expect(asset);
            fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect(asset);
        }

        // 2. RESTful interactions table matches CapabilityStatement declarations.
        let rest_sec = "RESTful interactions (`fhir-axum`, route table `SV2.1`)";
        let is_served = |s: &str| matches!(s, "•" | "~");
        assert!(is_served(&row_status(rest_sec, "`read`", 1)));
        assert!(interactions.contains("read"));
        assert!(is_served(&row_status(rest_sec, "`vread`", 1)));
        assert!(interactions.contains("vread"));
        assert!(is_served(&row_status(rest_sec, "`create`", 1)));
        assert!(interactions.contains("create"));
        assert!(is_served(&row_status(rest_sec, "`update`", 1)));
        assert!(interactions.contains("update"));
        assert!(is_served(&row_status(rest_sec, "`delete`", 1)));
        assert!(interactions.contains("delete"));
        assert!(is_served(&row_status(rest_sec, "`history-instance`", 1)));
        assert!(interactions.contains("history-instance"));
        assert!(is_served(&row_status(rest_sec, "`history-type`", 1)));
        assert!(interactions.contains("history-type"));
        assert!(sys_interactions.contains("history-system"));
        assert!(is_served(&row_status(rest_sec, "`search-type`", 1)));
        assert!(interactions.contains("search-type"));
        assert!(is_served(&row_status(rest_sec, "`conditional create`", 1)));
        assert_eq!(patient["conditionalCreate"], true);
        assert!(is_served(&row_status(rest_sec, "`conditional delete`", 1)));
        assert_eq!(patient["conditionalDelete"], "single");
        assert!(is_served(&row_status(rest_sec, "`conditional read`", 1)));
        assert_eq!(patient["conditionalRead"], "not-match");
        assert!(is_served(&row_status(rest_sec, "`capabilities`", 1)));
        assert_eq!(body["resourceType"], "CapabilityStatement");

        assert_eq!(row_status(rest_sec, "`search-system`", 1), "—");
        assert!(!sys_interactions.contains("search-system"));
        assert_eq!(row_status(rest_sec, "`conditional update`", 1), "—");
        assert!(patient.get("conditionalUpdate").is_none());
        assert_eq!(row_status(rest_sec, "`patch`", 1), "—");
        assert!(!interactions.contains("patch"));
        assert_eq!(row_status(rest_sec, "`batch` Bundle", 1), "—");
        assert!(!sys_interactions.contains("batch"));
        assert_eq!(row_status(rest_sec, "`transaction` Bundle", 1), "—");
        assert!(!sys_interactions.contains("transaction"));

        // 3. Search parameter types table matches `/metadata` searchParam types.
        assert_eq!(
            row_status(
                "Search",
                "token, string, date, number, quantity, reference, uri parameters",
                1
            ),
            "• specified"
        );
        for ty in [
            "token",
            "string",
            "date",
            "number",
            "quantity",
            "reference",
            "uri",
        ] {
            assert!(search_types.contains(ty), "missing searchParam type {ty}");
        }
        assert_eq!(
            row_status("Search", "composite and special parameters", 1),
            "—"
        );
        assert!(!search_types.contains("composite"));
        assert!(!search_types.contains("special"));

        let id_status = row_status("Search", "`_id`, `_lastUpdated`", 1);
        assert!(is_served(&id_status));
        let pat_params: std::collections::BTreeSet<&str> = patient["searchParam"]
            .as_array()
            .expect("Patient searchParam")
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert!(pat_params.contains("_id"));
        assert!(pat_params.contains("_lastUpdated"));

        // 4. Operations table agrees with CapabilityStatement operations.
        assert_eq!(row_status("Operations", "`$export` (system", 1), "~");
        assert!(sys_ops.contains("export"));
        assert_eq!(row_status("Operations", "`Patient/$export`", 1), "—");
        assert!(!res_ops.contains(&("Patient", "export")));
        assert_eq!(row_status("Operations", "`$everything`", 1), "—");
        assert!(!res_ops.contains(&("Patient", "everything")));
        assert_eq!(row_status("Operations", "`$validate`", 1), "—");
        assert!(!sys_ops.contains("validate"));
        assert_eq!(row_status("Operations", "`CodeSystem/$lookup`", 1), "~");
        assert_eq!(
            row_status("Operations", "`CodeSystem/$validate-code`", 1),
            "—"
        );
        assert!(!res_ops.contains(&("CodeSystem", "validate-code")));
        assert!(!res_ops.contains(&("ValueSet", "validate-code")));
        assert!(!res_ops.contains(&("ConceptMap", "translate")));
        if fhir_axum::terminology::get().is_some() {
            assert!(res_ops.contains(&("CodeSystem", "lookup")));
            assert!(res_ops.contains(&("CodeSystem", "subsumes")));
            assert!(res_ops.contains(&("ValueSet", "expand")));
        } else {
            assert!(!res_ops.contains(&("CodeSystem", "lookup")));
            assert!(!res_ops.contains(&("CodeSystem", "subsumes")));
            assert!(!res_ops.contains(&("ValueSet", "expand")));
        }
    })
    .await;
}

/// V9.3 / SV2.6: element-level write validation failures (`422`) and body
/// identity refusals (`400`) carry the failing FHIRPath location in
/// `issue[0].expression` and specific FHIR `IssueType` codes without echoing
/// submitted values (`SV2.7`).
#[tokio::test]
#[serial]
async fn validation_and_identity_failures_carry_fhirpath_expression_and_issue_code() {
    store_ready().await;
    request(|request, _ctx| async move {
        let auth = bearer("dr-who");
        let assert_oo = |text: &str, expected_code: &str, expected_expr: &[&str]| {
            let oo_val = body_of(text);
            let parsed: fhir::r5::resources::OperationOutcome =
                serde_json::from_str(text).expect("valid R5 OperationOutcome");
            let issues = fhir::validate::Validate::validate(&parsed);
            assert!(issues.is_empty(), "OperationOutcome invalid: {issues:?}");
            assert_eq!(oo_val["issue"][0]["code"], expected_code, "{text}");
            let exprs: Vec<&str> = oo_val["issue"][0]["expression"]
                .as_array()
                .expect("issue.expression array")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            assert_eq!(exprs, expected_expr, "{text}");
        };

        // 1. Missing required element -> 422, code = "required", expression = ["Observation.code"].
        let res = request
            .put("/r5/Observation/val-req")
            .add_header("authorization", &auth)
            .text(r#"{"resourceType":"Observation","id":"val-req","status":"final"}"#)
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert_oo(&res.text(), "required", &["Observation.code"]);

        // 2. Invalid primitive value -> 422, code = "value", expression = ["Patient.birthDate"], no echo.
        let secret = "bad-secret-date-99";
        let res = request
            .put("/r5/Patient/val-prim")
            .add_header("authorization", &auth)
            .text(format!(
                r#"{{"resourceType":"Patient","id":"val-prim","birthDate":"{secret}"}}"#
            ))
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert!(!res.text().contains(secret), "echoed value: {}", res.text());
        assert_oo(&res.text(), "value", &["Patient.birthDate"]);

        // 3. Mutually exclusive choice -> 422, code = "invariant", expression = ["Observation.valueInteger"].
        let res = request
            .put("/r5/Observation/val-choice")
            .add_header("authorization", &auth)
            .text(
                r#"{"resourceType":"Observation","id":"val-choice","status":"final",
                    "code":{"text":"Synthetic"},"valueString":"a","valueInteger":1}"#,
            )
            .content_type(FHIR_JSON)
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert_oo(&res.text(), "invariant", &["Observation.valueInteger"]);

        // 4. Unknown structural field on POST and conditional POST -> 422, code = "structure".
        for conditional in [false, true] {
            let mut req = request
                .post("/r5/Patient")
                .add_header("authorization", &auth);
            if conditional {
                req = req.add_header("if-none-exist", "family=NoSuchMatch999");
            }
            let res = req
                .text(r#"{"resourceType":"Patient","bogusField":1}"#)
                .content_type(FHIR_JSON)
                .await;
            assert_eq!(res.status_code(), 422, "{}", res.text());
            assert_oo(&res.text(), "structure", &["Patient.bogusField"]);
        }

        // 5. Body identity refusals -> 400 with FHIRPath expression.
        for (body, code, expr) in [
            (r#"{"active":true}"#, "required", &["Patient"][..]),
            (
                r#"{"resourceType":"Observation","id":"val-id","status":"final","code":{"text":"x"}}"#,
                "invariant",
                &["Patient.resourceType"][..],
            ),
            (
                r#"{"resourceType":"Patient","id":"other-id"}"#,
                "invariant",
                &["Patient.id"][..],
            ),
            (
                r#"{"resourceType":"Patient","id":123}"#,
                "invariant",
                &["Patient.id"][..],
            ),
        ] {
            let res = request
                .put("/r5/Patient/val-id")
                .add_header("authorization", &auth)
                .text(body)
                .content_type(FHIR_JSON)
                .await;
            assert_eq!(res.status_code(), 400, "{}", res.text());
            assert_oo(&res.text(), code, expr);
        }
    })
    .await;
}
