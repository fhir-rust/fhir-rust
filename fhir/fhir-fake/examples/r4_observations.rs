//! Random R4 Observations as NDJSON — the FHIR Bulk Data file format.
//!
//! ```sh
//! cargo run -p fhir-fake --features r4 --example r4_observations > obs.ndjson
//! ```
//!
//! Each line is one complete resource, the shape `$export` produces and most
//! bulk loaders read. The release is chosen by the marker type alone: swap
//! `R4` for `R4B`, `R5`, … (with its feature) and nothing else changes.

use std::io::Write as _;

use fhir_fake::Generator;
use fhir_fake::r4::R4;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut generator = Generator::<R4>::new(4);
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for _ in 0..10 {
        let observation = generator.resource("Observation")?;
        // One resource per line, no pretty-printing: that is NDJSON.
        serde_json::to_writer(&mut out, &observation)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}
