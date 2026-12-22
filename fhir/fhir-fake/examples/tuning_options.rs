//! How [`Options`] shape the output: sparse, default and dense.
//!
//! ```sh
//! cargo run -p fhir-fake --example tuning_options
//! ```
//!
//! Required elements are always written. `fill` is the chance each optional
//! element is too, `max_depth` how far down optional elements are considered,
//! and `max_repeat` the most entries a repeating element gets.

use fhir_fake::r5::R5;
use fhir_fake::{Generator, Options};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let presets = [
        ("minimal", Options::minimal()),
        ("default", Options::default()),
        ("dense", Options::dense()),
        // Built up from the default with the setters, which clamp their input.
        (
            "custom",
            Options::default()
                .with_fill(0.6)
                .with_max_depth(2)
                .with_max_repeat(5),
        ),
    ];

    for (name, options) in presets {
        let mut generator = Generator::<R5>::with_options(11, options);
        let encounter = generator.resource("Encounter")?;
        let json = serde_json::to_value(&encounter)?;
        let members = json.as_object().map_or(0, serde_json::Map::len);
        let bytes = json.to_string().len();
        println!(
            "{name:<8} fill {:.2} depth {} repeat {} -> {members:>2} top-level members, {bytes:>6} bytes",
            options.fill, options.max_depth, options.max_repeat
        );
    }

    // The smallest valid Observation R5 allows: status, code, and the marks.
    let mut minimal = Generator::<R5>::with_options(1, Options::minimal());
    println!(
        "\nminimal Observation:\n{}",
        serde_json::to_string_pretty(&minimal.resource("Observation")?)?
    );
    Ok(())
}
