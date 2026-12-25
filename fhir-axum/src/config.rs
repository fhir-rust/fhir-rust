//! Environment configuration, read so that absent and invalid differ.
//!
//! A setting that is not set takes its declared default (RCA-IN-3); a setting
//! that is set but not usable (not Unicode, not a number, not a flag) stops
//! startup with an error naming it (RCA-IN-4). Nothing here replaces an invalid
//! value with a default.

use std::ffi::OsString;

/// The value of `name`: `Ok(None)` when unset, an error when set but not
/// Unicode.
pub fn env_opt(name: &str) -> Result<Option<String>, String> {
    text(name, std::env::var_os(name))
}

/// The value of `name`, or `default` when it is unset.
pub fn env_or(name: &str, default: &str) -> Result<String, String> {
    // RCA-IN-3: absent only (FHIR_AXUM_* defaults are listed in INSTALL.md)
    Ok(env_opt(name)?.unwrap_or_else(|| default.to_string()))
}

/// A boolean setting: unset is `false`; `true`/`1` and `false`/`0` are the
/// only values accepted.
pub fn env_flag(name: &str) -> Result<bool, String> {
    flag(name, env_opt(name)?.as_deref())
}

/// Refuse to start while a setting still has the name `fhir-loco` read.
///
/// # Errors
///
/// Names every such variable.
pub fn refuse_old_names(names: impl IntoIterator<Item = std::ffi::OsString>) -> Result<(), String> {
    let mut old: Vec<String> = names
        .into_iter()
        .filter_map(|name| name.into_string().ok())
        .filter(|name| name.starts_with("FHIR_LOCO_"))
        .collect();
    if old.is_empty() {
        return Ok(());
    }
    old.sort();
    Err(format!(
        "{} no longer read: rename FHIR_LOCO_* to FHIR_AXUM_*",
        old.join(", ")
    ))
}

/// `FHIR_AXUM_DISCLOSURE_FAIL_OPEN`: serve content even when its disclosure
/// could not be recorded (`PR12.5`). Off unless set to `true`/`1`.
pub fn disclosure_fail_open() -> Result<bool, String> {
    env_flag("FHIR_AXUM_DISCLOSURE_FAIL_OPEN")
}

/// `FHIR_AXUM_ORACLE_R3_PASSWORD`, `…_R4_PASSWORD`, `…_R5_PASSWORD`: each FHIR
/// version is an Oracle user of its own (`M14.5`), and is served when its
/// password is set (`SV1.10a`).
///
/// # Errors
///
/// When none is set.
pub fn oracle_passwords() -> Result<Vec<(&'static str, String)>, String> {
    let mut passwords = Vec::new();
    for (version, name) in [
        ("r3", "FHIR_AXUM_ORACLE_R3_PASSWORD"),
        ("r4", "FHIR_AXUM_ORACLE_R4_PASSWORD"),
        ("r5", "FHIR_AXUM_ORACLE_R5_PASSWORD"),
    ] {
        passwords.extend(env_opt(name)?.map(|password| (version, password)));
    }
    if passwords.is_empty() {
        return Err(
            "FHIR_AXUM_BACKEND=oracle needs FHIR_AXUM_ORACLE_R3_PASSWORD, \
             FHIR_AXUM_ORACLE_R4_PASSWORD or FHIR_AXUM_ORACLE_R5_PASSWORD"
                .to_string(),
        );
    }
    Ok(passwords)
}

/// `FHIR_AXUM_BASE_URL`: the URL clients reach this service at, for `Location`
/// and `fullUrl` (`SV2.21a`). `None` when unset.
///
/// # Errors
///
/// When it is not an absolute `http` or `https` URL, or has a query, a
/// fragment, or credentials.
pub fn base_url() -> Result<Option<String>, String> {
    env_opt("FHIR_AXUM_BASE_URL")?
        .map(|url| service_base(&url))
        .transpose()
}

fn service_base(url: &str) -> Result<String, String> {
    let refused = || {
        "FHIR_AXUM_BASE_URL must be an http or https URL without a query, a fragment or \
         credentials"
            .to_string()
    };
    let uri: axum::http::Uri = url.parse().map_err(|_| refused())?;
    let host = uri.authority().ok_or_else(refused)?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || url.contains(['?', '#'])
        || host.as_str().contains('@')
    {
        return Err(refused());
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// `FHIR_AXUM_EXPORT_TTL_SECS`: whole seconds, default 3600 when unset. `0` is
/// valid and means exports expire at once: a job is created but never readable.
pub fn export_ttl_secs() -> Result<u64, String> {
    ttl_secs(env_opt("FHIR_AXUM_EXPORT_TTL_SECS")?.as_deref())
}

/// Default maximum concurrent requests accepted by the clinical listener (`SV4.2`).
pub const DEFAULT_MAX_IN_FLIGHT: usize = 512;

/// `FHIR_AXUM_MAX_IN_FLIGHT`: how many concurrent requests the clinical listener
/// handles at once before shedding with `503 Service Unavailable` (`SV4.2`).
/// Defaults to `512` when unset; `0` and non-numbers stop startup (`SV4.1`).
pub fn max_in_flight() -> Result<usize, String> {
    in_flight_limit(env_opt("FHIR_AXUM_MAX_IN_FLIGHT")?.as_deref())
}

fn in_flight_limit(raw: Option<&str>) -> Result<usize, String> {
    match raw {
        None => Ok(DEFAULT_MAX_IN_FLIGHT), // RCA-IN-3: absent only (concurrent in-flight cap)
        Some(v) => match v.trim().parse::<usize>() {
            Ok(n) if n >= 1 => Ok(n),
            _ => Err(format!(
                "FHIR_AXUM_MAX_IN_FLIGHT must be a positive whole number of requests, got {v:?}"
            )),
        },
    }
}

/// `FHIR_AXUM_EXPORT_MAX_JOBS`: how many exports may run at once, default 4 when
/// unset. `0` is valid and refuses every kick-off (`SV2.15c`).
pub fn export_max_jobs() -> Result<usize, String> {
    max_jobs(env_opt("FHIR_AXUM_EXPORT_MAX_JOBS")?.as_deref())
}

fn max_jobs(raw: Option<&str>) -> Result<usize, String> {
    match raw {
        None => Ok(4), // RCA-IN-3: absent only (exports running at once)
        Some(v) => v.trim().parse::<usize>().map_err(|_| {
            format!("FHIR_AXUM_EXPORT_MAX_JOBS must be a whole number of jobs, got {v:?}")
        }),
    }
}

fn text(name: &str, raw: Option<OsString>) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(v) => v
            .into_string()
            .map(Some)
            .map_err(|_| format!("{name} is set but is not valid Unicode")),
    }
}

fn flag(name: &str, raw: Option<&str>) -> Result<bool, String> {
    match raw {
        None => Ok(false), // RCA-IN-3: absent only (an unset flag is off)
        Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(other) => Err(format!("{name} must be true, 1, false or 0, got {other:?}")),
    }
}

fn ttl_secs(raw: Option<&str>) -> Result<u64, String> {
    match raw {
        None => Ok(3600), // RCA-IN-3: absent only (export file lifetime, one hour)
        Some(v) => v.trim().parse::<u64>().map_err(|_| {
            format!("FHIR_AXUM_EXPORT_TTL_SECS must be a whole number of seconds, got {v:?}")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_base_is_an_absolute_url_or_an_error() {
        assert_eq!(
            service_base("https://fhir.example.org/api/"),
            Ok("https://fhir.example.org/api".to_string())
        );
        for bad in [
            "",
            "/api",
            "fhir.example.org",
            "ftp://fhir.example.org",
            "https://fhir.example.org/?a=b",
            "https://fhir.example.org/#a",
            "https://user:secret@fhir.example.org",
        ] {
            let e = service_base(bad).expect_err(bad);
            assert!(!e.contains("secret"), "{e}");
        }
    }

    #[test]
    fn ttl_absent_is_the_default() {
        assert_eq!(ttl_secs(None), Ok(3600));
        assert_eq!(in_flight_limit(None), Ok(DEFAULT_MAX_IN_FLIGHT));
    }

    #[test]
    fn in_flight_limit_rejects_zero_and_non_numbers() {
        assert_eq!(in_flight_limit(Some(" 64 ")), Ok(64));
        for bad in ["0", "", "abc", "-1", "1.5"] {
            let err = in_flight_limit(Some(bad)).expect_err(bad);
            assert!(
                err.starts_with("FHIR_AXUM_MAX_IN_FLIGHT must be"),
                "unexpected error for {bad:?}: {err}"
            );
        }
    }

    #[test]
    fn ttl_supplied_is_used_or_rejected_never_defaulted() {
        assert_eq!(ttl_secs(Some("0")), Ok(0));
        assert_eq!(ttl_secs(Some(" 60 ")), Ok(60));
        for bad in ["", "abc", "-1", "1.5", "99999999999999999999"] {
            let err = ttl_secs(Some(bad)).expect_err(bad);
            assert!(
                err.starts_with("FHIR_AXUM_EXPORT_TTL_SECS must be"),
                "{err}"
            );
        }
    }

    #[test]
    fn export_job_limit_is_used_or_rejected_never_defaulted() {
        assert_eq!(max_jobs(None), Ok(4));
        assert_eq!(max_jobs(Some("0")), Ok(0));
        assert_eq!(max_jobs(Some(" 2 ")), Ok(2));
        for bad in ["", "abc", "-1", "1.5"] {
            let err = max_jobs(Some(bad)).expect_err(bad);
            assert!(
                err.starts_with("FHIR_AXUM_EXPORT_MAX_JOBS must be"),
                "{err}"
            );
        }
    }

    #[test]
    fn flag_absent_is_off_and_malformed_is_rejected() {
        assert_eq!(flag("X", None), Ok(false));
        assert_eq!(flag("X", Some("true")), Ok(true));
        assert_eq!(flag("X", Some("1")), Ok(true));
        assert_eq!(flag("X", Some("false")), Ok(false));
        assert_eq!(flag("X", Some("0")), Ok(false));
        for bad in ["", "yes", "TRUE", "2"] {
            let err = flag("X", Some(bad)).expect_err(bad);
            assert!(err.starts_with("X must be"), "{err}");
        }
    }

    #[test]
    fn a_setting_that_is_not_unicode_is_rejected() {
        assert_eq!(text("X", None), Ok(None));
        assert_eq!(text("X", Some("a".into())), Ok(Some("a".to_string())));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad = OsString::from_vec(vec![0x66, 0xff]);
            assert_eq!(
                text("X", Some(bad)),
                Err("X is set but is not valid Unicode".to_string())
            );
        }
    }

    #[test]
    fn disclosure_fail_open_reads_env_and_rejects_invalid_values() {
        struct Restore(Option<OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("FHIR_AXUM_DISCLOSURE_FAIL_OPEN", v),
                    None => std::env::remove_var("FHIR_AXUM_DISCLOSURE_FAIL_OPEN"),
                }
            }
        }
        let _restore = Restore(std::env::var_os("FHIR_AXUM_DISCLOSURE_FAIL_OPEN"));

        std::env::remove_var("FHIR_AXUM_DISCLOSURE_FAIL_OPEN");
        assert_eq!(disclosure_fail_open(), Ok(false));
        for (raw, expected) in [("true", true), ("1", true), ("false", false), ("0", false)] {
            std::env::set_var("FHIR_AXUM_DISCLOSURE_FAIL_OPEN", raw);
            assert_eq!(disclosure_fail_open(), Ok(expected), "{raw}");
        }
        std::env::set_var("FHIR_AXUM_DISCLOSURE_FAIL_OPEN", "maybe");
        let err = disclosure_fail_open().expect_err("invalid flag must refuse");
        assert!(err.contains("FHIR_AXUM_DISCLOSURE_FAIL_OPEN"), "{err}");
    }
}
