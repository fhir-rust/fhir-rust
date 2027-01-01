//! Command-line entry point for the FHIR® specifications code generator.
//!
//! ```sh
//! cargo run -p fhir-codegen -- r4                  # regenerate fhir-r4/src from the R4 definitions
//! cargo run -p fhir-codegen -- r5 --out tmp/out/r5 # regenerate R5 somewhere safe, to compare
//! cargo run -p fhir-codegen -- r4 --fake-tables  # regenerate fhir-fake/src/tables/r4.rs
//! ```
//!
//! See the [`fhir_codegen`] library for what the generator emits and how, and
//! [`fhir_codegen::fake_tables_gen`] for the `fhir-fake` tables.
// Nothing here has any business dereferencing a raw pointer: this code
// parses and reshapes untrusted clinical data, and memory safety is the
// property that keeps a malformed resource from becoming a vulnerability.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use fhir_codegen::{self as codegen, Version, fake_tables_gen};

/// What to generate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    /// The release's model: `fhir-rN/src`.
    Model,
    /// The release's lookup tables for `fhir-fake`.
    FakeTables,
    /// The release's `meta/required_codes.rs` alone.
    RequiredCodes,
}

/// How to run the generator.
struct Options {
    /// The release to generate.
    version: Version,
    /// What to generate for it.
    target: Target,
    /// Where to write it: a directory for the model, a file for the tables.
    out: PathBuf,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    match options.target {
        Target::Model => {
            println!(
                "Generating {} into {}",
                options.version.label(),
                options.out.display()
            );
            match codegen::generate_into(options.version, &options.out) {
                Ok(summary) => {
                    println!("{summary}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("generation failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Target::RequiredCodes => {
            println!(
                "Generating {} required code lists into {}",
                options.version.label(),
                options.out.display()
            );
            match codegen::write_required_codes(options.version, &options.out) {
                Ok(lists) => {
                    println!("{}: {lists} required value sets", options.version.label());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("generation failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Target::FakeTables => {
            println!(
                "Generating {} random-generation tables into {}",
                options.version.label(),
                options.out.display()
            );
            match fake_tables_gen::write_into(options.version, &options.out) {
                Ok(tables) => {
                    println!(
                        "{}: {} resource types, {} required value sets",
                        options.version.label(),
                        tables.resource_types.len(),
                        tables.value_sets.len()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("generation failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

const USAGE: &str = "\
Usage: cargo run -p fhir-codegen -- <release> [--out <path>] [--fake-tables | --required-codes]

  <release>        r2, r3, r4, r4b, r5, or r6 (also accepts dstu2/stu3 and
                   version numbers like 1.0.2, 6.0.0-ballot3)
  --out <path>     where to write (default: fhir-rN/src for the model,
                   fhir-fake/src/tables/rN.rs for --fake-tables,
                   fhir-rN/src/meta/required_codes.rs for --required-codes)
  --fake-tables  write the release's lookup tables for fhir-fake (its
                   resource types and required value sets) instead of its model

R5 has no default output directory for its model: the shipped fhir-r5/src
modules carry hand-written documentation that regeneration would overwrite, so
an explicit --out is required for it. Its --fake-tables and --required-codes
have a default.";

/// Parse the command line, defaulting the output path where it is safe to.
fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut version = None;
    let mut out = None;
    let mut target = Target::Model;
    let mut rest = args.iter();

    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--out" => {
                let dir = rest.next().ok_or("--out needs a directory")?;
                out = Some(PathBuf::from(dir));
            }
            "--fake-tables" => target = Target::FakeTables,
            "--required-codes" => target = Target::RequiredCodes,
            "-h" | "--help" => return Err("Showing usage.".to_string()),
            other => {
                version = Some(
                    Version::parse(other).ok_or_else(|| format!("unknown release {other:?}"))?,
                );
            }
        }
    }

    let version = version.ok_or("no release given")?;
    let out = match (out, target, version) {
        (Some(path), _, _) => path,
        // The tables are wholly generated, R5's included.
        (None, Target::FakeTables, _) => fake_tables_gen::default_path(version),
        (None, Target::RequiredCodes, _) => {
            version.source_dir().join("meta").join("required_codes.rs")
        }
        // R5 is the one release whose modules carry hand-written prose that
        // regeneration would destroy.
        (None, Target::Model, Version::R5) => {
            return Err(
                "refusing to regenerate over fhir-r5/src, which is hand-documented; \
                 pass --out to write elsewhere"
                    .to_string(),
            );
        }
        (None, Target::Model, _) => version.source_dir(),
    };
    Ok(Options {
        version,
        target,
        out,
    })
}
