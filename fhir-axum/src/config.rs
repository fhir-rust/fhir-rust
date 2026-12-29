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

/// Read a setting from either `name` or `{name}_FILE`.
///
/// Setting both is refused so an operator never gets a silent winner. When
/// `secret` is true on Unix, the file descriptor is checked directly (no
/// stat-then-open TOCTOU) and group/other-readable files are refused.
///
/// # Errors
///
/// Returns an error if both are set, the path is empty, the file cannot be
/// opened or read as UTF-8, a secret file has permissive mode bits, or the
/// file is empty after trimming trailing newlines.
pub fn env_or_file(name: &str, secret: bool) -> Result<Option<String>, String> {
    let file_var = format!("{name}_FILE");
    let direct = env_opt(name)?;
    let path = env_opt(&file_var)?;
    match (direct, path) {
        (Some(_), Some(_)) => Err(format!("both {name} and {file_var} are set; set only one")),
        (Some(v), None) => Ok(Some(v)),
        (None, Some(path)) => read_value_file(&file_var, &path, secret).map(Some),
        (None, None) => Ok(None),
    }
}

fn read_value_file(file_var: &str, path: &str, secret: bool) -> Result<String, String> {
    use std::io::Read as _;
    let trimmed_path = path.trim();
    if trimmed_path.is_empty() {
        return Err(format!("{file_var} is set but empty"));
    }
    let mut file = std::fs::File::open(trimmed_path)
        .map_err(|e| format!("{file_var} ({trimmed_path}): {e}"))?;
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = file
            .metadata()
            .map_err(|e| format!("{file_var} ({trimmed_path}): {e}"))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "{file_var} ({trimmed_path}) is readable by group or other (mode {:o}); \
                 chmod 600 or 400 it",
                mode & 0o777
            ));
        }
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|e| format!("{file_var} ({trimmed_path}): {e}"))?;
    let value = raw.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Err(format!("{file_var} ({trimmed_path}) is empty"));
    }
    Ok(value.to_string())
}

/// Load a port's audit-chain [`KeyRing`](fhir_sqlite_store::chain::KeyRing)
/// from either environment variables or secret files (`<PREFIX>_CHAIN_KEY_FILE`
/// and `<PREFIX>_CHAIN_KEYS_RETIRED_FILES`).
///
/// # Errors
///
/// Refuses mixing direct environment values and file-based values for signing
/// or retired keys, and propagates any unreadable, permissive, or malformed key.
pub fn chain_keys(prefix: &str) -> Result<fhir_sqlite_store::chain::KeyRing, String> {
    use fhir_sqlite_store::chain::KeyRing;
    let key_var = format!("{prefix}_CHAIN_KEY");
    let key_file_var = format!("{prefix}_CHAIN_KEY_FILE");
    let id_var = format!("{prefix}_CHAIN_KEY_ID");
    let retired_var = format!("{prefix}_CHAIN_KEYS_RETIRED");
    let retired_files_var = format!("{prefix}_CHAIN_KEYS_RETIRED_FILES");

    let has_key = env_opt(&key_var)?.is_some();
    let key_file = env_opt(&key_file_var)?;
    let has_retired = env_opt(&retired_var)?.is_some();
    let retired_files = env_opt(&retired_files_var)?;

    if has_key && key_file.is_some() {
        return Err(format!(
            "both {key_var} and {key_file_var} are set; set only one"
        ));
    }
    if has_retired && retired_files.is_some() {
        return Err(format!(
            "both {retired_var} and {retired_files_var} are set; set only one"
        ));
    }
    if key_file.is_none() && retired_files.is_none() {
        return KeyRing::from_env(prefix);
    }
    if has_key || has_retired {
        return Err(format!(
            "cannot mix {key_var}/{retired_var} with {key_file_var}/{retired_files_var}; \
             use either environment variables or files for all chain keys"
        ));
    }

    let id = match env_opt(&id_var)? {
        // RCA-IN-3: absent only (default chain key id matches KeyRing::from_env)
        None => "k1".to_string(),
        Some(v) => v,
    };
    let signing_path = match &key_file {
        Some(p) if p.trim().is_empty() => {
            return Err(format!("{key_file_var} is set but empty"));
        }
        Some(p) => Some(std::path::Path::new(p.trim())),
        None => None,
    };
    let mut retired = Vec::new();
    if let Some(raw_retired) = &retired_files {
        let trimmed = raw_retired.trim();
        if trimmed.is_empty() {
            return Err(format!("{retired_files_var} is set but empty"));
        }
        for entry in trimmed.split(',') {
            let entry = entry.trim();
            // Never echo `entry` in the error in case a secret value was passed.
            let (entry_id, entry_path) = entry
                .split_once('=')
                .ok_or_else(|| format!("{retired_files_var} entry is not id=path"))?;
            let entry_id = entry_id.trim();
            let entry_path = entry_path.trim();
            if entry_id.is_empty() || entry_path.is_empty() {
                return Err(format!("{retired_files_var} entry is not id=path"));
            }
            retired.push((entry_id.to_string(), std::path::PathBuf::from(entry_path)));
        }
    }
    KeyRing::from_files(signing_path.map(|p| (id.as_str(), p)), &retired)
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
        .filter(|name| name.as_encoded_bytes().starts_with(b"FHIR_LOCO_"))
        .map(|name| name.to_string_lossy().into_owned())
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
        passwords.extend(env_or_file(name, true)?.map(|password| (version, password)));
    }
    if passwords.is_empty() {
        return Err(
            "FHIR_AXUM_BACKEND=oracle needs FHIR_AXUM_ORACLE_R3_PASSWORD (or _FILE), \
             FHIR_AXUM_ORACLE_R4_PASSWORD (or _FILE), or FHIR_AXUM_ORACLE_R5_PASSWORD (or _FILE)"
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

/// `FHIR_AXUM_EXPORT_DIR`: directory for bulk export files, defaulting to a
/// sibling of `FHIR_AXUM_DB` (`fhir.sqlite.exports`).
///
/// # Errors
///
/// When `FHIR_AXUM_EXPORT_DIR` or `FHIR_AXUM_DB` is not valid Unicode, or
/// `FHIR_AXUM_EXPORT_DIR` is set to an empty string.
pub fn export_dir() -> Result<std::path::PathBuf, String> {
    if let Some(dir) = env_opt("FHIR_AXUM_EXPORT_DIR")? {
        if dir.trim().is_empty() {
            return Err("FHIR_AXUM_EXPORT_DIR must not be empty".to_string());
        }
        return Ok(std::path::PathBuf::from(dir));
    }
    let db = env_opt("FHIR_AXUM_DB")?.unwrap_or_else(|| "fhir.sqlite".to_string());
    let mut path = std::ffi::OsString::from(db);
    path.push(".exports");
    Ok(std::path::PathBuf::from(path))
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

    #[test]
    fn env_or_file_handles_direct_file_permissions_conflicts_and_empty_values() {
        let dir = std::env::temp_dir().join(format!("fhir-axum-envfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let key = "FHIR_AXUM_TEST_SECRET_VALUE";
        let key_file = "FHIR_AXUM_TEST_SECRET_VALUE_FILE";
        std::env::remove_var(key);
        std::env::remove_var(key_file);
        assert_eq!(env_or_file(key, true), Ok(None));

        // Direct env value only.
        std::env::set_var(key, "direct-val");
        assert_eq!(env_or_file(key, true), Ok(Some("direct-val".to_string())));

        // Conflict when both env and _FILE are set.
        let path = dir.join("secret.txt");
        std::fs::write(&path, "from-file\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        std::env::set_var(key_file, &path);
        let err = env_or_file(key, true).expect_err("both set must refuse");
        assert!(err.contains(key) && err.contains(key_file), "{err}");

        // File value only (trailing CRLF stripped).
        std::env::remove_var(key);
        assert_eq!(env_or_file(key, true), Ok(Some("from-file".to_string())));

        // Permissive secret file refused on Unix; non-secret file allowed.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = env_or_file(key, true).expect_err("0644 secret must refuse");
            assert!(err.contains("chmod 600"), "{err}");
            assert_eq!(env_or_file(key, false), Ok(Some("from-file".to_string())));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Empty file and whitespace path refused.
        std::fs::write(&path, "\n").unwrap();
        let err = env_or_file(key, true).expect_err("empty file must refuse");
        assert!(err.contains("empty"), "{err}");
        std::env::set_var(key_file, "   ");
        let err = env_or_file(key, true).expect_err("blank path must refuse");
        assert!(err.contains("empty"), "{err}");

        std::env::remove_var(key);
        std::env::remove_var(key_file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chain_keys_loads_files_and_refuses_conflicts_or_permissive_modes() {
        let dir = std::env::temp_dir().join(format!("fhir-axum-chainfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let prefix = "FHIR_AXUM_TEST_CK";
        let active = dir.join("active.key");
        let retired = dir.join("retired.key");
        std::fs::write(&active, format!("{}\n", "aa".repeat(32))).unwrap();
        std::fs::write(&retired, format!("{}\n", "bb".repeat(32))).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&active, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&retired, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let clear = || {
            for s in [
                "CHAIN_KEY",
                "CHAIN_KEY_FILE",
                "CHAIN_KEY_ID",
                "CHAIN_KEYS_RETIRED",
                "CHAIN_KEYS_RETIRED_FILES",
            ] {
                std::env::remove_var(format!("{prefix}_{s}"));
            }
        };
        clear();

        std::env::set_var(format!("{prefix}_CHAIN_KEY_FILE"), &active);
        std::env::set_var(format!("{prefix}_CHAIN_KEY_ID"), "active-1");
        std::env::set_var(
            format!("{prefix}_CHAIN_KEYS_RETIRED_FILES"),
            format!("old-1={}", retired.display()),
        );
        let ring = chain_keys(prefix).expect("load chain keys from files");
        assert_eq!(ring.signing().map(|k| k.id()), Some("active-1"));

        // Conflict when direct env key also set.
        std::env::set_var(format!("{prefix}_CHAIN_KEY"), "cc".repeat(32));
        let err = chain_keys(prefix).expect_err("conflict must refuse");
        assert!(err.contains("CHAIN_KEY_FILE"), "{err}");
        std::env::remove_var(format!("{prefix}_CHAIN_KEY"));

        // Malformed retired entry must not echo raw content.
        std::env::set_var(format!("{prefix}_CHAIN_KEYS_RETIRED_FILES"), "secret-no-eq");
        let err = chain_keys(prefix).expect_err("missing = must refuse");
        assert!(!err.contains("secret-no-eq"), "{err}");
        std::env::remove_var(format!("{prefix}_CHAIN_KEYS_RETIRED_FILES"));

        // Group/world-readable file refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&active, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = chain_keys(prefix).expect_err("0644 key must refuse");
            assert!(err.contains("chmod 600"), "{err}");
        }

        clear();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
