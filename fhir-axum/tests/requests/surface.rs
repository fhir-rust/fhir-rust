//! What the middleware around the handlers does, and must not do.

use serial_test::serial;

use super::{
    fhir::{bearer, store_ready},
    request,
};

/// `SV2.6`: the response is an `OperationOutcome` with this issue code.
fn assert_outcome(res: &axum_test::TestResponse, code: &str, what: &str) {
    assert_eq!(
        res.headers()["content-type"],
        "application/fhir+json",
        "{what}"
    );
    let body: serde_json::Value = res.json();
    assert_eq!(body["resourceType"], "OperationOutcome", "{what}");
    assert_eq!(body["issue"][0]["severity"], "error", "{what}");
    assert_eq!(body["issue"][0]["code"], code, "{what}");
    assert!(body.get("title").is_none(), "{what}: problem+json members");
}

/// `SV2.6`: the refusals that come from the layers around the handlers carry
/// an `OperationOutcome` too, and keep their status and headers.
#[tokio::test]
#[serial]
async fn refusals_outside_the_handlers_carry_an_operation_outcome() {
    store_ready().await;
    request(|request, _ctx| async move {
        // A method the path does not serve.
        for (path, allow) in [
            ("/r5/Patient/x", "GET,HEAD,PUT,DELETE"),
            ("/r5/metadata", "GET,HEAD"),
        ] {
            let res = request
                .patch(path)
                .add_header("authorization", bearer("dr-who"))
                .expect_failure()
                .await;
            assert_eq!(res.status_code(), 405, "{path}");
            assert_eq!(res.headers()["allow"], allow, "{path}");
            assert!(res.headers().contains_key("x-request-id"), "{path}");
            assert_outcome(&res, "not-supported", path);
        }

        // A body over the 32 MB limit (`SV4.2`). The text is the kind of
        // refusal, not the body (`SV2.7`).
        let big = format!(
            r#"{{"resourceType":"Patient","id":"big","text":{{"status":"generated","div":"{}"}}}}"#,
            "x".repeat(33 * 1024 * 1024)
        );
        let res = request
            .put("/r5/Patient/big")
            .add_header("authorization", bearer("dr-who"))
            .text(big)
            .content_type("application/fhir+json")
            .expect_failure()
            .await;
        assert_eq!(res.status_code(), 413);
        assert_outcome(&res, "too-long", "413");
        assert!(res.text().len() < 400, "the body is not echoed");

        // A cross-site write.
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", bearer("dr-who"))
            .add_header("sec-fetch-site", "cross-site")
            .text(r#"{"resourceType":"Patient"}"#)
            .content_type("application/fhir+json")
            .expect_failure()
            .await;
        assert_eq!(res.status_code(), 403);
        assert_outcome(&res, "forbidden", "403");
    })
    .await;
}

/// The credential check sits inside the standard middleware, so its refusal
/// has a request id and the security headers.
#[tokio::test]
#[serial]
async fn a_refusal_carries_the_standard_headers() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request.get("/r5/Patient/nobody").await;
        assert_eq!(res.status_code(), 401);
        for name in ["x-request-id", "x-content-type-options", "x-frame-options"] {
            assert!(res.headers().contains_key(name), "{name} is missing");
        }
    })
    .await;
}

/// `SV3.1`, `SV4.3`: nothing outside the FHIR routes answers without a
/// credential. No redirect for a trailing slash, and no open health route.
#[tokio::test]
#[serial]
async fn unrouted_paths_are_plain_404s() {
    store_ready().await;
    request(|request, _ctx| async move {
        for path in [
            "/r5/Patient/",
            "/r5/Patient/x/",
            "/no/such/path/at/all/here",
        ] {
            let res = request.get(path).expect_failure().await;
            assert_eq!(res.status_code(), 404, "{path}");
            assert!(!res.headers().contains_key("location"), "{path}");
            assert_outcome(&res, "not-found", path);
        }
        // These look like `/{version}/{rtype}`, so they need a credential.
        for path in ["/_health/live", "/_health/ready"] {
            let res = request.get(path).expect_failure().await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn no_origin_is_allowed_by_cors() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .get("/r5/metadata")
            .add_header("authorization", bearer("dr-who"))
            .add_header("origin", "https://example.org")
            .await;
        assert!(!res.headers().contains_key("access-control-allow-origin"));
    })
    .await;
}

/// `SV2.22`: a read of the version the client already holds is a `304`, and a
/// `PUT` that says `If-None-Match: *` writes only where there is nothing.
#[tokio::test]
#[serial]
async fn if_none_match_answers_304_to_a_read_and_412_to_a_replacement() {
    store_ready().await;
    request(|request, _ctx| async move {
        let body = serde_json::json!({"resourceType": "Patient", "id": "etag-1"});
        let put = || {
            request
                .put("/r5/Patient/etag-1")
                .add_header("authorization", bearer("dr-who"))
                .text(body.to_string())
                .content_type("application/fhir+json")
        };
        let created = put().await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let tag = created.headers()["etag"].to_str().unwrap().to_string();

        let read = request
            .get("/r5/Patient/etag-1")
            .add_header("authorization", bearer("dr-who"))
            .add_header("if-none-match", tag)
            .await;
        assert_eq!(read.status_code(), 304);
        assert!(read.text().is_empty());

        // RFC 9110 13.1.2: the resource exists, so it is not replaced.
        let again = put()
            .add_header("if-none-match", "*")
            .expect_failure()
            .await;
        assert_eq!(again.status_code(), 412, "{}", again.text());
        assert_outcome(&again, "conflict", "If-None-Match on an existing resource");
        let kept = request
            .get("/r5/Patient/etag-1")
            .add_header("authorization", bearer("dr-who"))
            .await;
        assert_eq!(kept.headers()["etag"], "W/\"1\"", "nothing was written");

        // Where there is nothing, it creates: never existed, or deleted.
        let fresh = serde_json::json!({"resourceType": "Patient", "id": "etag-2"});
        let create_only = || {
            request
                .put("/r5/Patient/etag-2")
                .add_header("authorization", bearer("dr-who"))
                .add_header("if-none-match", "*")
                .text(fresh.to_string())
                .content_type("application/fhir+json")
        };
        assert_eq!(create_only().await.status_code(), 201);
        assert_eq!(create_only().await.status_code(), 412);
        let deleted = request
            .delete("/r5/Patient/etag-2")
            .add_header("authorization", bearer("dr-who"))
            .await;
        assert_eq!(deleted.status_code(), 204);
        assert_eq!(create_only().await.status_code(), 201);

        // With If-Match too, the two cannot both hold.
        let both = put()
            .add_header("if-none-match", "*")
            .add_header("if-match", "W/\"1\"")
            .expect_failure()
            .await;
        assert_eq!(both.status_code(), 412, "{}", both.text());

        // A precondition that is not checked is refused, not ignored.
        for value in ["W/\"1\"", "W/\"7\"", "nonsense"] {
            let res = put()
                .add_header("if-none-match", value)
                .expect_failure()
                .await;
            assert_eq!(res.status_code(), 400, "{value}: {}", res.text());
        }
        let kept = request
            .get("/r5/Patient/etag-1")
            .add_header("authorization", bearer("dr-who"))
            .await;
        assert_eq!(kept.headers()["etag"], "W/\"1\"", "nothing was written");
    })
    .await;
}

/// `SV2.3b`: a body that gives one key twice is refused, because storing the
/// last value would drop the other without a word.
#[tokio::test]
#[serial]
async fn a_body_with_a_repeated_key_is_refused() {
    store_ready().await;
    request(|request, _ctx| async move {
        for body in [
            r#"{"resourceType":"Patient","id":"dup-1","gender":"male","gender":"female"}"#,
            r#"{"resourceType":"Patient","id":"dup-1","name":[{"family":"A","family":"B"}]}"#,
            r#"{"resourceType":"Patient","id":"dup-1","active":true,"\u0061ctive":false}"#,
        ] {
            for res in [
                request
                    .put("/r5/Patient/dup-1")
                    .add_header("authorization", bearer("dr-who"))
                    .text(body)
                    .content_type("application/fhir+json")
                    .expect_failure()
                    .await,
                request
                    .post("/r5/Patient")
                    .add_header("authorization", bearer("dr-who"))
                    .text(body)
                    .content_type("application/fhir+json")
                    .expect_failure()
                    .await,
            ] {
                assert_eq!(res.status_code(), 400, "{body}: {}", res.text());
                assert_outcome(&res, "structure", body);
                // `SV2.7`: nothing that was sent comes back.
                assert!(!res.text().contains("female"), "{}", res.text());
            }
        }
        let read = request
            .get("/r5/Patient/dup-1")
            .add_header("authorization", bearer("dr-who"))
            .expect_failure()
            .await;
        assert_eq!(read.status_code(), 404, "nothing was stored");

        // The same key in different objects is not a repeat, and numbers,
        // which the parser hands over as objects, are not mistaken for one.
        let res = request
            .put("/r5/Observation/dup-2")
            .add_header("authorization", bearer("dr-who"))
            .text(
                r#"{"resourceType":"Observation","id":"dup-2","status":"final",
                    "code":{"text":"a"},"valueQuantity":{"value":1.50},
                    "component":[{"code":{"text":"a"},"valueInteger":1},
                                 {"code":{"text":"b"},"valueInteger":2}]}"#,
            )
            .content_type("application/fhir+json")
            .await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
    })
    .await;
}

/// The path part of an address under `base`.
fn under<'a>(base: &str, address: &'a str) -> &'a str {
    address
        .strip_prefix(base)
        .unwrap_or_else(|| panic!("{address} is not under {base}"))
}

/// `SV2.15`, `SV2.21a`: every address an export gives out is built from
/// `FHIR_AXUM_BASE_URL`, path and all, so that a client behind a proxy that
/// publishes the service under a path can follow it.
#[tokio::test]
#[serial]
async fn export_addresses_keep_the_path_of_the_base_url() {
    const BASE: &str = "https://fhir.example.org/api";
    struct Unset;
    impl Drop for Unset {
        fn drop(&mut self) {
            std::env::remove_var("FHIR_AXUM_BASE_URL");
        }
    }
    store_ready().await;
    let _unset = Unset;
    std::env::set_var("FHIR_AXUM_BASE_URL", format!("{BASE}/"));
    request(|request, _ctx| async move {
        let put = request
            .put("/r5/Patient/based-1")
            .add_header("authorization", bearer("dr-who"))
            .text(r#"{"resourceType":"Patient","id":"based-1"}"#)
            .content_type("application/fhir+json")
            .await;
        assert!(put.status_code().is_success(), "{}", put.text());

        let kick = request
            .get("/r5/$export?_type=Patient")
            .add_header("authorization", bearer("dr-who"))
            .add_header("prefer", "respond-async")
            .await;
        assert_eq!(kick.status_code(), 202, "{}", kick.text());
        let status = kick.headers()["content-location"].to_str().expect("text");
        let status = under(BASE, status).to_string();
        assert!(status.starts_with("/r5/$export-status/"), "{status}");

        let mut manifest = None;
        for _ in 0..500 {
            let res = request
                .get(&status)
                .add_header("authorization", bearer("dr-who"))
                .await;
            if res.status_code() == 200 {
                manifest = Some(res.json::<serde_json::Value>());
                break;
            }
            assert_eq!(res.status_code(), 202, "{}", res.text());
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let manifest = manifest.expect("the export completes");
        assert_eq!(
            manifest["request"],
            format!("{BASE}/r5/$export?_type=Patient")
        );
        let file = manifest["output"][0]["url"].as_str().expect("url");
        let file = under(BASE, file);
        assert!(file.starts_with("/r5/$export-file/"), "{file}");
        let res = request
            .get(file)
            .add_header("authorization", bearer("dr-who"))
            .await;
        assert_eq!(res.status_code(), 200);
    })
    .await;
}

/// A browser marks a cross-site write, and it is refused before the handler.
#[tokio::test]
#[serial]
async fn a_cross_site_write_is_refused() {
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", bearer("dr-who"))
            .add_header("sec-fetch-site", "cross-site")
            .text(r#"{"resourceType":"Patient"}"#)
            .content_type("application/fhir+json")
            .expect_failure()
            .await;
        assert_eq!(res.status_code(), 403);
    })
    .await;
}

/// RUSTSEC-2026-0650: a body that hides nesting inside `serde_json`'s private
/// `RawValue` key is refused. Before `serde_json` 1.0.157 it overflowed the
/// stack and ended the process.
#[tokio::test]
#[serial]
async fn deeply_nested_raw_values_are_refused_not_fatal() {
    let slash = '\\';
    let mut body = "1".to_string();
    for _ in 0..400 {
        let text = format!("{}{body}{}", "[".repeat(120), "]".repeat(120))
            .replace(slash, &format!("{slash}u005c"))
            .replace('"', &format!("{slash}u0022"));
        body = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    store_ready().await;
    request(|request, _ctx| async move {
        let res = request
            .post("/r5/Patient")
            .add_header("authorization", bearer("dr-who"))
            .text(body)
            .content_type("application/fhir+json")
            .expect_failure()
            .await;
        assert_eq!(res.status_code(), 400, "{}", res.text());
    })
    .await;
}
