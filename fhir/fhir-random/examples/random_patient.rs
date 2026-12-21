//! One random R5 `Patient`, printed as pretty FHIR JSON.
//!
//! ```sh
//! cargo run -p fhir-random --example random_patient          # seed 1
//! cargo run -p fhir-random --example random_patient -- 99    # another seed
//! ```
//!
//! The output passes `fhir`'s own validation, carries the HL7 `HTEST`
//! ("test health data") security label, and contains no realistic personal
//! data: names are nature words such as `SyntheticCedar`.

use fhir::r5::R5;
use fhir_random::Generator;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The seed is the whole story: the same seed prints the same Patient.
    let seed = std::env::args()
        .nth(1)
        .map(|s| s.parse::<u64>())
        .transpose()?
        .unwrap_or(1);

    let mut generator = Generator::<R5>::new(seed);
    let patient = generator.resource("Patient")?;

    // `patient` is the typed `fhir::r5::resources::Resource`; serializing it
    // gives canonical FHIR JSON with `resourceType` first.
    println!("{}", serde_json::to_string_pretty(&patient)?);
    Ok(())
}
