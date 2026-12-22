//! A FHIR message: a `Bundle` of `type: message`, header first.
//!
//! ```sh
//! cargo run -p fhir-fake --example message_bundle
//! ```
//!
//! FHIR messaging packs a `MessageHeader` and the resources it is about (its
//! *focus*) into one Bundle. This draws one with a chosen focus, then one
//! with random focus types, and shows how the header points at its focus.

use fhir_fake::Generator;
use fhir_fake::r5::R5;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut generator = Generator::<R5>::new(5);

    // Focus types chosen by the caller, in order.
    let admit = generator.message_with(&["Patient", "Encounter"])?;
    let json = serde_json::to_value(&admit)?;
    assert_eq!(json["type"], "message");

    let entries = json["entry"].as_array().ok_or("a message has entries")?;
    let header = &entries[0]["resource"];
    println!("header: {} {}", header["resourceType"], header["id"]);

    // Each focus reference is the fullUrl of a later entry.
    for (reference, entry) in header["focus"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(&entries[1..])
    {
        assert_eq!(reference["reference"], entry["fullUrl"]);
        println!(
            "  focus {} -> {}",
            entry["fullUrl"].as_str().unwrap_or_default(),
            entry["resource"]["resourceType"]
        );
    }

    // Three focus resources of random types.
    let random = generator.message(3)?;
    println!("\n{}", serde_json::to_string_pretty(&random)?);
    Ok(())
}
