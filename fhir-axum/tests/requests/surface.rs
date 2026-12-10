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
            .add_header("content-type", "application/fhir+json")
            .text(big)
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
            .add_header("content-type", "application/fhir+json")
            .text(r#"{"resourceType":"Patient"}"#)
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
/// write carrying the same header is still a write.
#[tokio::test]
#[serial]
async fn if_none_match_answers_304_to_a_read_only() {
    store_ready().await;
    request(|request, _ctx| async move {
        let body = serde_json::json!({"resourceType": "Patient", "id": "etag-1"});
        let put = || {
            request
                .put("/r5/Patient/etag-1")
                .add_header("authorization", bearer("dr-who"))
                .add_header("content-type", "application/fhir+json")
                .text(body.to_string())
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

        let again = put().add_header("if-none-match", "*").await;
        assert_eq!(again.status_code(), 200, "{}", again.text());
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
            .add_header("content-type", "application/fhir+json")
            .text(r#"{"resourceType":"Patient"}"#)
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
            .add_header("content-type", "application/fhir+json")
            .text(body)
            .expect_failure()
            .await;
        assert_eq!(res.status_code(), 400, "{}", res.text());
    })
    .await;
}
