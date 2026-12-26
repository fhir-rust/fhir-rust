//! Idempotent schema initializer for container deployments and operators.
//!
//! Uses the exact same backend resolution, `*_FILE` secret-mount loading, and
//! relational-map release verification (`SV1.2a`) as `fhir_axum-cli`.

#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]

use fhir_axum::store::{init_schemas, BackendSettings};

fn usage() {
    println!("usage: fhir_axum-init [r3] [r4] [r5]");
    println!("Initializes FHIR® store schemas idempotently (defaults to r5).");
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    fhir_axum::config::refuse_old_names(std::env::vars_os().map(|(name, _)| name))?;

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.iter().any(|a| a == "-h" || a == "--help") {
        usage();
        return Ok(());
    }

    let mut versions: Vec<&str> = Vec::new();
    for arg in &raw_args {
        if arg.starts_with('-') {
            return Err(format!("unknown flag {arg:?} (expected r3, r4, or r5)"));
        }
        match arg.as_str() {
            "r3" => versions.push("r3"),
            "r4" => versions.push("r4"),
            "r5" => versions.push("r5"),
            other => {
                return Err(format!(
                    "unknown FHIR version {other:?} (expected r3, r4, or r5)"
                ));
            }
        }
    }
    if versions.is_empty() {
        versions.push("r5");
    }

    let settings = BackendSettings::from_env()?;
    let engine = settings.engine();
    let results = init_schemas(settings.as_config(), &versions).await?;
    for (version, checksum, created) in results {
        let state = if created {
            "initialized"
        } else {
            "already initialized"
        };
        println!("{state} {engine} {version} ({checksum})");
    }
    Ok(())
}
