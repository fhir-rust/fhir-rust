//! # `fhir` — the FHIR® command-line tool
//!
//! Generates seeded, reproducible, **random FHIR resources and message
//! Bundles** that pass the [`fhir`] model's own validation, as JSON or NDJSON.
//! The generation itself is the [`fhir_random`] library; this binary is its
//! command line.
//!
//! ```sh
//! cargo install fhir-cli               # installs the `fhir` binary
//!
//! fhir random Patient                  # one R5 Patient, pretty JSON
//! fhir random -r r4 -n 100 -f ndjson   # 100 R4 resources of random types, NDJSON
//! fhir random -s 42 Observation        # reproducible: seed 42 always gives this one
//! fhir random --message --focus 2      # a message Bundle with two focus resources
//! fhir types -r r4                     # the resource types R4 defines
//! fhir releases                        # the releases this build supports
//! ```
//!
//! ## Seeds
//!
//! Without `--seed`, a seed is taken from the clock and **printed to stderr**
//! (`fhir: seed 1734801234567 …`), so any run can be reproduced exactly by
//! passing it back. Output goes to stdout (or `--output`), so the note never
//! mixes with the data.
//!
//! ## Output is test data
//!
//! Every resource carries the HL7 `HTEST` ("test health data") security
//! label and a `synthetic-random` tag in `meta`; text is built from nature
//! words, never names. Valid structure does not make it clinically plausible —
//! see the `fhir-random` documentation.
//!
//! ## Exit status
//!
//! `0` on success (including when a downstream reader such as `head` closes
//! the pipe early), `1` when generation or writing fails, `2` for a usage
//! error.
//!
//! ## Trademarks
//!
//! HL7®, and FHIR® are the registered trademarks of Health Level Seven
//! International and their use of these trademarks does not constitute an
//! endorsement by HL7.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use fhir_random::{Generator, Options, RandomRelease};

/// Generate random, valid FHIR® test data.
///
/// Every resource passes the fhir crate's validation and is labelled as test
/// data (meta.security HTEST). Structurally valid; not clinically plausible.
#[derive(Debug, Parser)]
#[command(name = "fhir", version, about, long_about = None, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate random resources or message Bundles.
    #[command(after_help = RANDOM_EXAMPLES)]
    Random(RandomArgs),
    /// List the resource types a release defines.
    Types {
        /// The FHIR release.
        #[arg(short, long, value_enum, default_value_t = Release::R5)]
        release: Release,
    },
    /// List the FHIR releases this build of the tool supports.
    Releases,
}

const RANDOM_EXAMPLES: &str = "\
Examples:
  fhir random Patient                     one R5 Patient, pretty JSON
  fhir random -n 3 Patient Observation    three, each a Patient or an Observation
  fhir random -r r4 -n 1000 -f ndjson     a bulk-data style NDJSON file of R4
  fhir random -s 42 --fill 0.9 Encounter  a densely populated, reproducible Encounter
  fhir random --message --focus 2         a FHIR message Bundle";

#[derive(Debug, Args)]
struct RandomArgs {
    /// Resource types to draw from (e.g. Patient Observation). Each item is a
    /// uniformly chosen one of them; with none, any type the release defines.
    #[arg(value_name = "TYPE")]
    types: Vec<String>,

    /// The FHIR release.
    #[arg(short, long, value_enum, default_value_t = Release::R5)]
    release: Release,

    /// How many to generate.
    #[arg(short = 'n', long, default_value_t = 1)]
    count: usize,

    /// The seed. The same seed and options always give the same output.
    /// Without one, a seed is chosen and printed to stderr.
    #[arg(short, long)]
    seed: Option<u64>,

    /// Probability (0.0–1.0) that each optional element is populated.
    #[arg(long, default_value_t = Options::default().fill, value_parser = parse_fill)]
    fill: f64,

    /// Levels of nesting at which optional elements are still considered.
    #[arg(long, default_value_t = Options::default().max_depth)]
    max_depth: usize,

    /// Most entries a repeating element gets.
    #[arg(long, default_value_t = Options::default().max_repeat)]
    max_repeat: usize,

    /// Generate FHIR message Bundles (type "message") instead of resources.
    /// The TYPE arguments, if any, are then the focus resource types.
    #[arg(long)]
    message: bool,

    /// Focus resources per message, when no TYPE is given.
    #[arg(long, default_value_t = 1, requires = "message")]
    focus: usize,

    /// Output format.
    #[arg(short, long, value_enum, default_value_t = Format::Pretty)]
    format: Format,

    /// Write to this file instead of stdout.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,

    /// Do not print the chosen seed to stderr.
    #[arg(short, long)]
    quiet: bool,
}

/// A FHIR release, by its short name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Release {
    /// DSTU2 (1.0.2).
    R2,
    /// STU3 (3.0.2).
    R3,
    /// R4 (4.0.1).
    R4,
    /// R4B (4.3.0).
    R4b,
    /// R5 (5.0.0).
    R5,
    /// R6 ballot draft (6.0.0-ballot3); requires the `r6` feature.
    R6,
}

/// How to write a sequence of resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    /// Indented JSON: one object, or an array when --count is more than one.
    Pretty,
    /// Compact JSON: one object, or an array when --count is more than one.
    Json,
    /// One compact resource per line (FHIR Bulk Data's NDJSON).
    Ndjson,
}

/// Why a command failed, for the one-line message on stderr.
type Failure = Box<dyn std::error::Error>;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Random(args) => random(&args),
        Command::Types { release } => types(release),
        Command::Releases => {
            releases();
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // A reader that stops early (`fhir random -n 1000 | head`) is not an
        // error: the user got what they asked for.
        Err(e) if is_broken_pipe(e.as_ref()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fhir: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Run `$body` with `$R` bound to the marker type of `$release`, or fail
/// with a message naming the cargo feature to enable.
macro_rules! with_release {
    ($release:expr, $R:ident => $body:expr) => {{
        match $release {
            #[cfg(feature = "r2")]
            Release::R2 => {
                type $R = fhir::r2::R2;
                $body
            }
            #[cfg(feature = "r3")]
            Release::R3 => {
                type $R = fhir::r3::R3;
                $body
            }
            #[cfg(feature = "r4")]
            Release::R4 => {
                type $R = fhir::r4::R4;
                $body
            }
            #[cfg(feature = "r4b")]
            Release::R4b => {
                type $R = fhir::r4b::R4B;
                $body
            }
            #[cfg(feature = "r5")]
            Release::R5 => {
                type $R = fhir::r5::R5;
                $body
            }
            #[cfg(feature = "r6")]
            Release::R6 => {
                type $R = fhir::r6::R6;
                $body
            }
            #[allow(unreachable_patterns)]
            other => Err(not_compiled(other)),
        }
    }};
}

/// `fhir random`: pick the release, then run generically over it.
fn random(args: &RandomArgs) -> Result<(), Failure> {
    let seed = args.seed.unwrap_or_else(clock_seed);
    if args.seed.is_none() && !args.quiet {
        eprintln!("fhir: seed {seed} (pass --seed {seed} to reproduce)");
    }
    let options = Options::default()
        .with_fill(args.fill)
        .with_max_depth(args.max_depth)
        .with_max_repeat(args.max_repeat);
    with_release!(args.release, R => generate::<R>(args, seed, options))
}

/// Generate `args.count` items for release `R` and write them.
fn generate<R: RandomRelease>(
    args: &RandomArgs,
    seed: u64,
    options: Options,
) -> Result<(), Failure> {
    let mut generator = Generator::<R>::with_options(seed, options);
    let types: Vec<&str> = args.types.iter().map(String::as_str).collect();

    let sink: Box<dyn Write> = match &args.output {
        Some(path) => {
            Box::new(std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?)
        }
        None => Box::new(io::stdout().lock()),
    };
    let mut out = BufWriter::new(sink);

    // Arrays are opened and closed by hand so a large --count streams
    // instead of being collected in memory first.
    let array = args.count != 1 && args.format != Format::Ndjson;
    if array {
        out.write_all(b"[")?;
    }
    for i in 0..args.count {
        let item = if args.message {
            if types.is_empty() {
                generator.message(args.focus)?
            } else {
                generator.message_with(&types)?
            }
        } else {
            generator.one_of(&types)?
        };
        if array && i > 0 {
            out.write_all(b",")?;
        }
        match args.format {
            Format::Pretty => {
                if array {
                    out.write_all(b"\n")?;
                }
                serde_json::to_writer_pretty(&mut out, &item)?;
            }
            Format::Json => serde_json::to_writer(&mut out, &item)?,
            Format::Ndjson => {
                serde_json::to_writer(&mut out, &item)?;
                out.write_all(b"\n")?;
            }
        }
    }
    if array {
        out.write_all(if args.format == Format::Pretty {
            b"\n]"
        } else {
            b"]"
        })?;
    }
    if args.format != Format::Ndjson {
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}

/// `fhir types`: one resource type per line.
fn types(release: Release) -> Result<(), Failure> {
    with_release!(release, R => {
        let mut out = io::stdout().lock();
        for name in R::resource_types() {
            writeln!(out, "{name}")?;
        }
        Ok(())
    })
}

/// `fhir releases`: the compiled-in releases, one per line.
fn releases() {
    for (name, label, compiled) in [
        ("r2", "DSTU2 1.0.2", cfg!(feature = "r2")),
        ("r3", "STU3 3.0.2", cfg!(feature = "r3")),
        ("r4", "R4 4.0.1", cfg!(feature = "r4")),
        ("r4b", "R4B 4.3.0", cfg!(feature = "r4b")),
        ("r5", "R5 5.0.0", cfg!(feature = "r5")),
        ("r6", "R6 6.0.0-ballot3 (draft)", cfg!(feature = "r6")),
    ] {
        if compiled {
            println!("{name}\t{label}");
        }
    }
}

/// The error for a release this binary was built without.
fn not_compiled(release: Release) -> Failure {
    let name = release
        .to_possible_value()
        .map_or_else(|| format!("{release:?}"), |v| v.get_name().to_string());
    format!(
        "this build of fhir does not include FHIR {name}; reinstall with \
         `cargo install fhir-cli --features {name}`"
    )
    .into()
}

/// A seed from the clock: nanoseconds since the Unix epoch, folded to 64 bits.
fn clock_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| {
            let nanos = d.as_nanos();
            // Fold the high bits in rather than truncating them away.
            u64::try_from(nanos & u128::from(u64::MAX)).unwrap_or(0)
                ^ u64::try_from(nanos >> 64).unwrap_or(0)
        })
}

/// `--fill` must be a probability.
fn parse_fill(s: &str) -> Result<f64, String> {
    let fill: f64 = s.parse().map_err(|e| format!("{e}"))?;
    if (0.0..=1.0).contains(&fill) {
        Ok(fill)
    } else {
        Err(format!("{fill} is not between 0.0 and 1.0"))
    }
}

/// Whether an error is (or wraps) a closed pipe.
fn is_broken_pipe(e: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(io) = e.downcast_ref::<io::Error>() {
        return io.kind() == io::ErrorKind::BrokenPipe;
    }
    if let Some(json) = e.downcast_ref::<serde_json::Error>() {
        return json.io_error_kind() == Some(io::ErrorKind::BrokenPipe);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn fill_must_be_a_probability() {
        assert_eq!(parse_fill("0.5"), Ok(0.5));
        assert!(parse_fill("1.5").is_err());
        assert!(parse_fill("x").is_err());
    }

    #[test]
    fn focus_requires_message() {
        assert!(Cli::try_parse_from(["fhir", "random", "--focus", "2"]).is_err());
        assert!(Cli::try_parse_from(["fhir", "random", "--message", "--focus", "2"]).is_ok());
    }
}
