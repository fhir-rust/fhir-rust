//! One instance of every R5 resource type, with its size — a coverage sweep.
//!
//! ```sh
//! cargo run -p fhir-random --example every_resource_type
//! ```
//!
//! Every type the release defines, drawn once each and validated. This is
//! what the crate's own tests do (for every release, over several seeds), and
//! a quick way to see the generator's reach.

use fhir::r5::R5;
use fhir_random::{Generator, RandomRelease};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut generator = Generator::<R5>::new(0);
    let mut total = 0;
    for resource_type in R5::resource_types() {
        let resource = generator.resource(resource_type)?;
        let bytes = serde_json::to_string(&resource)?.len();
        total += bytes;
        println!("{resource_type:<36} {bytes:>7} bytes");
    }
    println!(
        "\n{} resource types, {total} bytes of valid FHIR R5 JSON",
        R5::resource_types().len()
    );
    Ok(())
}
