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

/// `FHIR_AXUM_EXPORT_TTL_SECS`: whole seconds, default 3600 when unset. `0` is
/// valid and means exports expire at once: a job is created but never readable.
pub fn export_ttl_secs() -> Result<u64, String> {
    ttl_secs(env_opt("FHIR_AXUM_EXPORT_TTL_SECS")?.as_deref())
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
    fn ttl_absent_is_the_default() {
        assert_eq!(ttl_secs(None), Ok(3600));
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
}
