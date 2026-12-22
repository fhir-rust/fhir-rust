# `fake_data` — Make reproducible fake data with the `fake` feature

Run with:

```sh
cargo run --example fake_data --features fake
```

`fhir::fake` is the [`fhir-fake`](https://crates.io/crates/fhir-fake) crate:
seeded random resources and message Bundles that pass this crate's own
validation. They are structurally valid, not clinically plausible, and each
one is labelled as test data.

## The program

```rust
use fhir::fake::{Generator, Options};
use fhir::r5::R5;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The seed is the whole story: the same seed gives the same bytes.
    let mut generator = Generator::<R5>::with_options(42, Options::minimal());
    let patient = generator.resource("Patient")?;
    println!("{}", serde_json::to_string_pretty(&patient)?);

    let again = Generator::<R5>::with_options(42, Options::minimal()).resource("Patient")?;
    assert_eq!(patient, again);

    // A message is a Bundle: a MessageHeader followed by its focus resources.
    let message = serde_json::to_value(generator.message_with(&["Encounter"])?)?;
    assert_eq!(message["type"], "message");
    println!(
        "{} entries in the message",
        message["entry"].as_array().map_or(0, Vec::len)
    );
    Ok(())
}
```

*Source: [`fhir/examples/fake_data.rs`](../fhir/examples/fake_data.rs) in the repository.*
