use axa::{AppContext, Environment};
use axum_test::TestServer;

mod backend_contract;
mod fhir;
mod home;
mod surface;
mod terminology;

/// Boot the app as `start` does and hand the test a server over its router.
async fn request<F, Fut>(test: F)
where
    F: FnOnce(TestServer, AppContext) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    // Boot refuses a missing asset directory (SV4.1); `store_ready` installs
    // from this one.
    std::env::set_var(
        "FHIR_AXUM_ASSETS",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fhir-sqlite/crates/fhir-sqlite-map/assets"
        ),
    );
    let (ctx, router) = fhir_axum::app::boot(Environment::Test).await.expect("boot");
    test(TestServer::new(router), ctx).await;
}
