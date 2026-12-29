// Nothing here has any business dereferencing a raw pointer: this code
// parses and reshapes untrusted clinical data, and memory safety is the
// property that keeps a malformed resource from becoming a vulnerability.
#![forbid(unsafe_code)]
// See the crate root: the size of `axa::Error` is the library's.
#![allow(clippy::result_large_err)]

use clap::CommandFactory;

#[tokio::main]
async fn main() -> axa::Result<()> {
    // Axa's parser owns the deployment guards. Customize only the help
    // display, then let Axa validate every command that actually runs.
    let mut args = std::env::args_os().skip(1);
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
            .get_matches();
    }
    fhir_axum::app::run(axa::cli::parse(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_DESCRIPTION"),
    ))
    .await
}
