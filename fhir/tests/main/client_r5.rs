//! The R5 REST client against a mock server.
//!
//! An integration test in the facade rather than a unit test in
//! fhir-core: the client is generic over the release, so exercising it
//! needs a concrete release model, which the core crate does not have.

#![cfg(all(feature = "client", feature = "r5"))]

use fhir::client::{Client, ClientError, ReleaseClientError};
use fhir::r5::resources::{Patient, Resource};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn read_returns_resource() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient/pat-1"))
        .and(header("accept", "application/fhir+json"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(::serde_json::json!({
                "resourceType": "Patient", "id": "pat-1", "active": true
            })),
        )
        .mount(&server)
        .await;

    let client = Client::new(server.uri());
    let resource = client.read("Patient", "pat-1").await.unwrap();
    match resource {
        Resource::Patient(p) => assert_eq!(p.id.unwrap().0, "pat-1"),
        other => panic!("expected Patient, got {other:?}"),
    }
}

#[tokio::test]
async fn search_returns_bundle() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(::serde_json::json!({
                "resourceType": "Bundle", "type": "searchset",
                "entry": [{ "resource": { "resourceType": "Patient", "id": "a" } }]
            })),
        )
        .mount(&server)
        .await;

    let client = Client::new(server.uri());
    let bundle = client
        .search("Patient", &[("name", "chalmers")])
        .await
        .unwrap();
    assert_eq!(bundle.iter_resources().count(), 1);
}

/// Spec 13 acceptance 5: an id is data, not a path.
#[tokio::test]
async fn a_hostile_id_cannot_retarget_the_request() {
    let server = MockServer::start().await;
    // The *encoded* path is what the server must see. If `id` were
    // interpolated raw, this would read `/Patient/other` instead.
    Mock::given(method("GET"))
        .and(path("/Patient/..%2FPatient%2Fother"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(::serde_json::json!({
                "resourceType": "Patient", "id": "safe"
            })),
        )
        .mount(&server)
        .await;

    let client = Client::new(server.uri());
    let resource = client
        .read("Patient", "../Patient/other")
        .await
        .expect("the encoded path is the one requested");
    match resource {
        Resource::Patient(p) => assert_eq!(p.id.unwrap().0, "safe"),
        other => panic!("expected Patient, got {other:?}"),
    }
}

/// Spec 13 acceptance 4: a server that accepts the connection and then
/// stops talking must produce a timeout, not a hang.
#[tokio::test]
async fn a_stalled_server_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient/slow"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_secs(30))
                .set_body_json(::serde_json::json!({"resourceType": "Patient"})),
        )
        .mount(&server)
        .await;

    // `Client::new` installs the process-wide rustls provider that a bare
    // `reqwest::Client::builder()` (built `rustls-no-provider`) needs; without
    // it this test only passed when another test happened to run first.
    let _ = Client::new(server.uri());
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(150))
        .build()
        .expect("client");
    let client = Client::with_http(server.uri(), http);
    let err = client
        .read("Patient", "slow")
        .await
        .expect_err("should time out");
    match err {
        ClientError::Http(e) => assert!(e.is_timeout(), "expected a timeout, got {e}"),
        other => panic!("expected a transport timeout, got {other:?}"),
    }
}

/// The body cap is a ceiling on what a peer can make us allocate.
#[tokio::test]
async fn an_oversized_body_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient/big"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(4096)))
        .mount(&server)
        .await;

    let client = Client::new(server.uri()).with_max_body(1024);
    match client.read("Patient", "big").await {
        Err(ClientError::BodyTooLarge { limit }) => assert_eq!(limit, 1024),
        other => panic!("expected BodyTooLarge, got {other:?}"),
    }
}

/// `Debug` output reaches logs and panic messages, so it must not carry
/// a resource (spec R13.10).
#[test]
fn debug_output_does_not_leak_the_body() {
    let err: ClientError = ReleaseClientError::Status {
        status: 500,
        body: "{\"resourceType\":\"Patient\",\"name\":[{\"family\":\"Sensitive\"}]}".to_string(),
    };
    let rendered = format!("{err:?}");
    assert!(!rendered.contains("Sensitive"), "leaked: {rendered}");
    assert!(rendered.contains("body_len"));
}

#[tokio::test]
async fn error_status_parses_operation_outcome() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient/missing"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(::serde_json::json!({
                "resourceType": "OperationOutcome",
                "issue": [{ "severity": "error", "code": "not-found",
                            "diagnostics": "no such Patient" }]
            })),
        )
        .mount(&server)
        .await;

    let client = Client::new(server.uri());
    let err = client.read("Patient", "missing").await.unwrap_err();
    match err {
        ClientError::Outcome { status, outcome } => {
            assert_eq!(status, 404);
            assert_eq!(outcome.issue.len(), 1);
        }
        other => panic!("expected Outcome, got {other:?}"),
    }
}

/// A searchset whose `next` link is `next`.
fn page_linking_to(next: &str) -> ::serde_json::Value {
    ::serde_json::json!({
        "resourceType": "Bundle", "type": "searchset",
        "link": [{ "relation": "next", "url": next }]
    })
}

/// R13.9: the bearer token must not follow a `next` link to another origin.
/// Mutation-verified (R13.18): with `same_origin` bypassed, the foreign
/// server receives the request and its `expect(0)` fails.
#[tokio::test]
async fn a_cross_origin_next_link_is_refused_and_gets_no_token() {
    let home = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(page_linking_to(&format!(
                "{}/Patient?page=2",
                elsewhere.uri()
            ))),
        )
        .mount(&home)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&elsewhere)
        .await;

    let client = Client::new(home.uri()).with_bearer_token(|| Some("secret".to_string()));
    let first = client.search("Patient", &[]).await.unwrap();
    let err = client.next_page(&first).await.expect_err("must refuse");
    let ReleaseClientError::Url(msg) = &err else {
        panic!("expected a Url error, got {err:?}");
    };
    assert!(msg.contains("origin"), "{msg}");
    assert!(
        !msg.contains("page=2"),
        "the link's query must not be echoed: {msg}"
    );
}

/// A same-origin `next` link, absolute or relative, is followed with the token.
#[tokio::test]
async fn a_same_origin_next_link_is_followed_with_the_token() {
    use wiremock::matchers::{header, query_param};
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient"))
        .and(query_param("page", "2"))
        .and(header("authorization", "Bearer secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page_linking_to("/Patient?page=3")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/Patient"))
        .and(query_param("page", "3"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(::serde_json::json!({
                "resourceType": "Bundle", "type": "searchset"
            })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = Client::new(server.uri()).with_bearer_token(|| Some("secret".to_string()));
    let first: fhir::r5::resources::Bundle =
        ::serde_json::from_value(page_linking_to(&format!("{}/Patient?page=2", server.uri())))
            .unwrap();
    let second = client.next_page(&first).await.unwrap().expect("page 2");
    let third = client
        .next_page(&second)
        .await
        .unwrap()
        .expect("page 3 (relative link)");
    assert!(client.next_page(&third).await.unwrap().is_none());
}

#[tokio::test]
async fn relative_next_links_resolve_against_the_service_base() {
    use wiremock::matchers::query_param;

    let server = MockServer::start().await;
    for (link, expected_path) in [
        ("Patient?page=2", "/fhir/r5/Patient"),
        ("?page=2", "/fhir/r5"),
        ("/pages?page=2", "/pages"),
    ] {
        Mock::given(method("GET"))
            .and(path(expected_path))
            .and(query_param("page", "2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(::serde_json::json!({
                    "resourceType": "Bundle", "type": "searchset"
                })),
            )
            .expect(2)
            .mount(&server)
            .await;
        let first = ::serde_json::from_value(page_linking_to(link)).unwrap();
        for suffix in ["/fhir/r5", "/fhir/r5/"] {
            let client = Client::new(format!("{}{suffix}", server.uri()));
            assert!(client.next_page(&first).await.unwrap().is_some());
        }
    }
}

#[tokio::test]
async fn a_zero_page_budget_sends_no_request() {
    let server = MockServer::start().await;
    let pages = Client::new(server.uri())
        .search_all("Patient", &[], 0)
        .await
        .unwrap();
    assert!(pages.is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn search_all_stops_when_the_last_page_has_no_next_link() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/fhir/r5/Patient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page_linking_to("pages/2")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fhir/r5/pages/2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(::serde_json::json!({
                "resourceType": "Bundle", "type": "searchset"
            })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let client = Client::new(format!("{}/fhir/r5", server.uri()));
    let pages = client.search_all("Patient", &[], 5).await.unwrap();
    assert_eq!(pages.len(), 2);
}

/// R13.9 "bounded": `max_pages` is the number of requests, not one fewer.
/// Against a server whose paging never ends, `search_all(.., 2)` must issue
/// exactly two requests. Mutation-verified: checking the budget after the
/// request (the previous order) makes this see three.
#[tokio::test]
async fn search_all_spends_exactly_its_page_budget() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Patient"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page_linking_to(&format!("{}/Patient?more=1", server.uri()))),
        )
        .expect(2)
        .mount(&server)
        .await;

    let client = Client::new(server.uri());
    let pages = client.search_all("Patient", &[], 2).await.unwrap();
    assert_eq!(pages.len(), 2);
    let one = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page_linking_to(&format!("{}/Patient?more=1", one.uri()))),
        )
        .expect(1)
        .mount(&one)
        .await;
    let pages = Client::new(one.uri())
        .search_all("Patient", &[], 1)
        .await
        .unwrap();
    assert_eq!(pages.len(), 1);
}

/// Audit F-127: the typed structs carry no `resourceType`, so the client has
/// to supply it, or every documented typed write is refused by the server.
#[tokio::test]
async fn typed_writes_send_resource_type() {
    let server = MockServer::start().await;
    let reply = || {
        ResponseTemplate::new(200)
            .set_body_json(::serde_json::json!({"resourceType": "Patient", "id": "abc"}))
    };
    let sent = ::serde_json::json!({"resourceType": "Patient", "id": "abc", "active": true});
    for (verb, at, times) in [("POST", "/Patient", 2), ("PUT", "/Patient/abc", 2)] {
        Mock::given(method(verb))
            .and(path(at))
            .and(header("accept", "application/fhir+json"))
            .and(header("content-type", "application/fhir+json"))
            .and(header("prefer", "return=representation"))
            .and(body_json(sent.clone()))
            .respond_with(reply())
            .expect(times)
            .mount(&server)
            .await;
    }

    let client = Client::new(server.uri());
    let patient = Patient {
        id: Some(fhir::r5::types::String("abc".to_string())),
        active: Some(fhir::r5::types::Boolean(true)),
        ..Default::default()
    };
    client.create("Patient", &patient).await.unwrap();
    client
        .create_conditional("Patient", &patient, "identifier=x")
        .await
        .unwrap();
    client.update("Patient", "abc", &patient).await.unwrap();
    client
        .update_if_match("Patient", "abc", &patient, "W/\"1\"")
        .await
        .unwrap();
}

/// A body that says it is something else, or is not an object at all, is
/// refused before anything is sent.
#[tokio::test]
async fn a_write_whose_body_contradicts_the_type_sends_nothing() {
    let server = MockServer::start().await;
    let client = Client::new(server.uri());
    for body in [
        ::serde_json::json!({"resourceType": "Observation"}),
        ::serde_json::json!({"resourceType": 5}),
        ::serde_json::json!(["Patient"]),
    ] {
        for result in [
            client.create("Patient", &body).await,
            client
                .create_conditional("Patient", &body, "identifier=x")
                .await,
            client.update("Patient", "abc", &body).await,
        ] {
            assert!(
                matches!(result, Err(ReleaseClientError::Url(_))),
                "{body} must be refused"
            );
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// Audit F-202 (spec R13.7c): a server may answer a write without a body. It
/// has succeeded all the same, and the `Location` is how to find the resource.
#[tokio::test]
async fn a_write_answered_without_a_body_keeps_its_location_and_etag() {
    let server = MockServer::start().await;
    let at = "https://fhir.example/Patient/abc/_history/1";
    for (verb, on, status, body) in [
        ("POST", "/Patient", 201, ""),
        ("PUT", "/Patient/abc", 200, " \r\n"),
        ("PUT", "/Patient/none", 204, ""),
    ] {
        let mut answer = ResponseTemplate::new(status).set_body_string(body);
        if status != 204 {
            answer = answer
                .insert_header("location", at)
                .insert_header("etag", "W/\"1\"");
        }
        Mock::given(method(verb))
            .and(path(on))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    let client = Client::new(server.uri());
    let patient = Patient::default();
    for (status, response) in [
        (201, client.create_with_response("Patient", &patient).await),
        (
            201,
            client
                .create_conditional_with_response("Patient", &patient, "identifier=x")
                .await,
        ),
        (
            200,
            client
                .update_with_response("Patient", "abc", &patient)
                .await,
        ),
        (
            200,
            client
                .update_if_match_with_response("Patient", "abc", &patient, "W/\"0\"")
                .await,
        ),
    ] {
        let response = response.expect("the write succeeded");
        assert_eq!(response.status, status);
        assert_eq!(response.location.as_deref(), Some(at));
        assert_eq!(response.etag.as_deref(), Some("W/\"1\""));
        assert!(response.resource.is_none());
        assert!(!format!("{response:?}").contains("abc"), "{response:?}");
    }
    let bare = client.update_with_response("Patient", "none", &patient);
    let bare = bare.await.expect("the write succeeded");
    assert_eq!((bare.status, bare.location, bare.etag), (204, None, None));

    // The methods that return only the resource have none to return. Their
    // error carries the 2xx status and the location.
    match client.create("Patient", &patient).await {
        Err(ClientError::Status { status: 201, body }) => {
            assert!(body.contains("succeeded") && body.contains(at), "{body}");
        }
        other => panic!("expected the status, got {other:?}"),
    }
}

#[tokio::test]
async fn a_write_answered_with_the_resource_returns_it_with_its_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Patient"))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("location", "Patient/abc/_history/1")
                .insert_header("etag", "W/\"1\"")
                .set_body_json(::serde_json::json!({"resourceType": "Patient", "id": "abc"})),
        )
        .mount(&server)
        .await;
    let response = Client::new(server.uri())
        .create_with_response("Patient", &Patient::default())
        .await
        .unwrap();
    assert_eq!(response.status, 201);
    assert_eq!(response.location.as_deref(), Some("Patient/abc/_history/1"));
    assert_eq!(response.etag.as_deref(), Some("W/\"1\""));
    match response.resource {
        Some(Resource::Patient(p)) => assert_eq!(p.id.unwrap().0, "abc"),
        other => panic!("expected the patient, got {other:?}"),
    }
}
