//! Reproducing a draw from its seed — the property a failing test relies on.
//!
//! ```sh
//! cargo run -p fhir-fake --example reproducible
//! ```
//!
//! A [`Generator`] is a stream: each call advances it. Two generators with the
//! same seed and options, making the same calls, produce identical output.
//! So when a randomized test fails, logging the seed is enough to replay it.

use fhir_fake::Generator;
use fhir_fake::r5::R5;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let seed = 20_261_221;

    // Draw a small stream of mixed resources twice from the same seed.
    let first = draw(seed)?;
    let second = draw(seed)?;
    assert_eq!(first, second, "the same seed must replay the same stream");
    println!("seed {seed} replayed {} resources identically", first.len());

    // A different seed gives a different stream.
    let other = draw(seed + 1)?;
    assert_ne!(first, other);
    println!("seed {} drew a different stream, as it should", seed + 1);

    // The pattern for a randomized test: log the seed before using it.
    for seed in 0..3_u64 {
        let mut generator = Generator::<R5>::new(seed);
        let resource = generator.any_resource()?;
        let json = serde_json::to_value(&resource)?;
        println!("seed {seed}: {}", json["resourceType"]);
    }
    Ok(())
}

/// Five resources, serialized, from one seed.
fn draw(seed: u64) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut generator = Generator::<R5>::new(seed);
    let mut out = Vec::new();
    for resource_type in [
        "Patient",
        "Encounter",
        "Observation",
        "Condition",
        "Procedure",
    ] {
        out.push(serde_json::to_string(&generator.resource(resource_type)?)?);
    }
    Ok(out)
}
