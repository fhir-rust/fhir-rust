# fhir-fake

Seeded, reproducible, **random FHIR® resources and message Bundles** that pass
the [`fhir`](https://crates.io/crates/fhir) crate's own validation — for
tests, fuzzing, load generation and demos, across DSTU2, STU3, R4, R4B, R5 and
the R6 ballot.

```rust
use fhir_fake::r5::R5;
use fhir_fake::Generator;

fn main() -> Result<(), fhir_fake::Error> {
let mut generator = Generator::<R5>::new(42);          // the seed is the whole story
let patient = generator.resource("Patient")?;           // a typed fhir_fake::r5 Resource
let message = generator.message_with(&["Encounter"])?; // a Bundle of type "message"
println!("{}", serde_json::to_string_pretty(&patient).unwrap());
Ok(())
}
```

Add it with `cargo add fhir-fake`, or use it through the
[`fhir`](https://crates.io/crates/fhir) crate's `fake` feature as
`fhir::fake`. It re-exports the release models it generates (`fhir_fake::r5`,
`fhir_fake::r4`, …), which are the same types as `fhir::r5`, `fhir::r4`, ….

For the command line, install [`fhir-cli`](https://crates.io/crates/fhir-cli)
and run `fhir fake Patient`.

## What it guarantees

- **Valid.** Every value has been deserialized into the release's typed model
  and passed `Validate` — cardinality, primitive formats, the `required` value
  sets the model has as enums, and the invariants the model enforces. Draws that
  fail are redrawn, never returned. The test suite draws every resource type of
  every release under three option presets and checks first-draw failures stay
  under 2% (measured: under 1%).
- **Bound codes.** `Validate` checks a `required` binding only where the model
  has an enum for the value set. The generator honours the others too: a
  `code`, `Coding`, `CodeableConcept` or `CodeableReference` bound with
  `required` strength is drawn from the value set wherever the definitions list
  its codes in full (for R5 and R6, a code system named and not shipped is taken
  from R4B's definitions). Where they do not (all languages, media types and other
  sets defined by a grammar or an outside code system), the value may not be in
  the set.
- **Reproducible.** Same seed + same options + same calls = the same bytes, on
  every platform. The PRNG is ChaCha8 (`rand_chacha`), whose stream is fixed by
  the algorithm and documented as portable. Within a crate version.
- **Marked as test data.** `meta.security` carries the HL7® v3 ActReason
  `HTEST` label, and `meta.tag` a `synthetic-random` tag. Text is nature
  words, never names; URLs are under `example.org`.

## What it does not do

It is **not clinically plausible**: a random Observation has a random code and
value, and references point at ids that do not exist. For believable patient
histories use a clinical simulator; use this for *coverage of the FHIR model*.

## Features

One per release, each compiling that release's model: `r2`, `r3`, `r4`, `r4b`, `r5`
(default), `r6` (ballot draft, outside the semver promise).

## Examples

```sh
cargo run -p fhir-fake --example fake_patient -- 99
cargo run -p fhir-fake --example reproducible
cargo run -p fhir-fake --example message_bundle
cargo run -p fhir-fake --example every_resource_type
cargo run -p fhir-fake --example tuning_options
cargo run -p fhir-fake --features r4 --example r4_observations > obs.ndjson
```

## How it works

It walks the release's compiled-in `meta` element table (the facts the
model's validation reads), so one implementation covers every type of every
release. The resource-type list and the codes of `required` value sets come from
tables `fhir-codegen` generates from the specification
(`cargo run -p fhir-codegen -- r4 --fake-tables`).

## Licence

Same as `fhir`: MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR
GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0. See [LICENSE.md](LICENSE.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
