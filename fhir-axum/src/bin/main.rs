// Nothing here has any business dereferencing a raw pointer: this code
// parses and reshapes untrusted clinical data, and memory safety is the
// property that keeps a malformed resource from becoming a vulnerability.
#![forbid(unsafe_code)]
// See the crate root: the size of `axa::Error` is the library's.
#![allow(clippy::result_large_err)]

use std::ffi::OsString;

use clap::{Arg, ArgAction, CommandFactory};
use fhir_axum::store::{upgrade_schemas, BackendSettings};

const BACK_UP: &str = "Back up the database before upgrading it: an upgrade cannot be undone.";

/// `upgrade` (`SV1.2b`). `axa` has no such command, so it is read here.
fn upgrade_command() -> clap::Command {
    let flag = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .action(ArgAction::SetTrue)
            .help(help)
    };
    clap::Command::new("upgrade")
        .about(
            "Move an installed schema to the map in FHIR_AXUM_ASSETS; back up the database first",
        )
        .arg(
            Arg::new("version")
                .num_args(0..)
                .value_parser(["r3", "r4", "r5"])
                .help("The versions to upgrade [default: every installed one]"),
        )
        .arg(flag(
            "allow-destructive",
            "Also drop the tables and columns the new map no longer has, and what they hold",
        ))
        .arg(flag(
            "reshred-moved",
            "Carry data that the new map keeps somewhere else",
        ))
}

/// The arguments from `upgrade` on, when that is the command given. The one
/// option that may come before a command is `--environment`.
fn upgrade_arguments(args: &[OsString]) -> Option<&[OsString]> {
    let mut at = 0;
    while let Some(arg) = args.get(at).and_then(|a| a.to_str()) {
        match arg {
            "upgrade" => return args.get(at..),
            "-e" | "--environment" => at += 2,
            a if a.starts_with("-e") || a.starts_with("--environment=") => at += 1,
            _ => break,
        }
    }
    None
}

async fn upgrade(args: &[OsString]) -> Result<(), String> {
    let given = upgrade_command()
        .bin_name("fhir_axum-cli upgrade")
        .get_matches_from(args);
    let versions: Vec<&str> = given
        .get_many::<String>("version")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let opts = fhir_sqlite_store::UpgradeOpts {
        allow_destructive: given.get_flag("allow-destructive"),
        reshred_moved: given.get_flag("reshred-moved"),
    };
    fhir_axum::config::refuse_old_names(std::env::vars_os().map(|(name, _)| name))?;
    let settings = BackendSettings::from_env()?;
    let engine = settings.engine();
    eprintln!("{BACK_UP}");
    upgrade_schemas(settings.as_config(), &versions, opts, |version, report| {
        println!(
            "upgraded {engine} {version}: {} added, {} dropped, {} values refolded, \
             {} resources re-shredded",
            report.additive, report.destructive, report.folded, report.reshredded
        );
    })
    .await
}

#[tokio::main]
async fn main() -> axa::Result<()> {
    // Axa's parser owns the deployment guards. Customize only the help
    // display, then let Axa validate every command that actually runs.
    let given: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(args) = upgrade_arguments(&given) {
        if let Err(e) = upgrade(args).await {
            eprintln!("fhir_axum-cli upgrade: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let mut args = given.iter();
    if args.len() == 0 || args.any(|arg| arg == "help" || arg == "--help" || arg == "-h") {
        axa::cli::Cli::command()
            .name(env!("CARGO_PKG_NAME"))
            .version(env!("CARGO_PKG_VERSION"))
            .about(env!("CARGO_PKG_DESCRIPTION"))
            .mut_subcommand("health", |cmd| cmd.hide(true))
            .mut_subcommand("task", |cmd| cmd.hide(true))
            .mut_subcommand("db", |cmd| cmd.hide(true))
            .mut_subcommand("start", |cmd| cmd
                .mut_arg("worker", |arg| arg.hide(true))
                .mut_arg("all", |arg| arg.hide(true)))
            .mut_subcommand("check", |cmd| cmd.about(
                "Validate listener and service settings, including key files, without opening the database"))
            .subcommand(upgrade_command())
            .get_matches();
    }
    fhir_axum::app::run(axa::cli::parse(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_DESCRIPTION"),
    ))
    .await
}
