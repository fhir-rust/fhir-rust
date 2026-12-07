use super::request;
use serial_test::serial;

#[tokio::test]
#[serial]
async fn can_get_home() {
    // Boot needs the auth key and store; do not rely on an earlier test having set them.
    super::fhir::store_ready().await;
    request(|request, _ctx| async move {
        let res = request.get("/api").await;

        assert_eq!(res.status_code(), 200);
        res.assert_json(&serde_json::json!({"app_name":"fhir-axum"}));
    })
    .await;
}
