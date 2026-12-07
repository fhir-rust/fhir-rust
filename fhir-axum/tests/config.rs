//! What production runs with when the deployment sets nothing (**F-59**,
//! `SV4.1`). These need no database.

use axa::{config::MB, logger::Format, Environment};

fn production() -> axa::config::Config {
    fhir_axum::app::config(&Environment::Production).expect("production settings are accepted")
}

/// `O10.8`: resource limits at the edge.
#[test]
fn production_bounds_the_body_and_the_request_time() {
    let cfg = production();
    assert_eq!(cfg.http.body_limit, 32 * MB);
    assert_eq!(cfg.http.timeout_seconds, 30);
}

/// `axa` binds every interface in production unless told otherwise. This
/// service must not: it carries PHI over plain HTTP.
#[test]
fn production_listens_on_loopback_port_5150() {
    let cfg = production();
    assert_eq!(cfg.server.binding, "127.0.0.1");
    assert_eq!(cfg.server.port, 5150);
}

#[test]
fn production_sends_no_cors_and_compresses_nothing() {
    let cfg = production();
    assert!(
        cfg.http.cors_origins.is_empty(),
        "{:?}",
        cfg.http.cors_origins
    );
    assert!(!cfg.http.compression);
}

/// `SV4.6`.
#[test]
fn production_logs_are_json() {
    assert!(matches!(production().logger.format, Format::Json));
}

#[test]
fn a_setting_under_its_old_name_is_refused_by_name() {
    use fhir_axum::config::refuse_old_names;
    assert!(refuse_old_names(["FHIR_AXUM_DB".into(), "PATH".into()]).is_ok());
    let err = refuse_old_names(["FHIR_LOCO_PG_DSN".into(), "FHIR_LOCO_DB".into()])
        .expect_err("old names");
    assert!(
        err.starts_with("FHIR_LOCO_DB, FHIR_LOCO_PG_DSN no longer read"),
        "{err}"
    );
}
