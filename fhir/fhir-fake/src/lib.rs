//! # fhir-fake
//!
//! Seeded, reproducible, **random FHIR® resources and messages** that pass the
//! `fhir` model's own validation — for tests, fuzzing, load generation,
//! demos, and anywhere else you need many realistic-*shaped* FHIR documents
//! and would rather not hand-write them.
//!
//! ```
//! use fhir_fake::r5::R5;
//! use fhir_fake::Generator;
//!
//! let mut generator = Generator::<R5>::new(42);
//! let observation = generator.resource("Observation")?;
//! println!("{}", serde_json::to_string_pretty(&observation).unwrap());
//! # Ok::<(), fhir_fake::Error>(())
//! ```
//!
//! ## What you get, and what you don't
//!
//! **Structurally valid.** Every value returned has been deserialized into the
//! release's typed model and passed its `Validate`: cardinality, primitive
//! formats (`id`, `code`, `uri`, …), codes from every `required` value set
//! the model types as an enum, and the invariants the model enforces
//! (`ele-1`, `ext-1`, `dom-2`, `dom-4`, `qty-3`, `att-1`, `inv-1`, `drq-1`;
//! see the `fhir` crate's spec 10). A draw that fails is discarded and redrawn,
//! never returned.
//!
//! **Bound codes.** `Validate` checks a `required` binding only where the model
//! has an enum for the value set. The generator honours the others too: a
//! `code`, `Coding`, `CodeableConcept` or `CodeableReference` bound with
//! `required` strength is drawn from the value set wherever the definitions
//! list its codes in full (for R5 and R6, a code system named and not shipped is
//! taken from R4B's definitions). Where they do not (all languages, media types and
//! other sets defined by a grammar or an outside code system), the value may
//! not be in the set.
//!
//! **Not clinically plausible.** A random `Observation` has a random code, a
//! random value and a random subject. Nothing here models physiology,
//! terminology semantics, or how real records relate to each other —
//! references are well-formed but point at ids that do not exist. If you need
//! believable patient histories, use a clinical simulator such as Synthea;
//! use this when you need *coverage* of the FHIR model.
//!
//! **Unmistakably synthetic.** Every resource carries, in `meta`:
//!
//! - the HL7 v3 `ActReason` security label **`HTEST`** ("test health
//!   data") — the standard way to say a record is test data, which
//!   FHIR-aware systems can filter on; and
//! - a tag `synthetic-random` in the system [`SYNTHETIC_TAG_SYSTEM`].
//!
//! Text is built from a list of nature words ("Synthetic cedar willow 412"),
//! never from name or address corpora, so no generated value can coincide
//! with a real person's data. URLs live under `example.org` (RFC 2606). This
//! matters in a clinical code base: test data that looks real is test data
//! that ends up somewhere real.
//!
//! ## Reproducibility
//!
//! A [`Generator`] is a deterministic stream seeded by a `u64`. The same
//! seed, [`Options`] and sequence of calls produce byte-for-byte the same
//! resources, on every platform — the PRNG is ChaCha8 from `rand_chacha`, whose
//! stream is fixed by the algorithm and documented as portable. Record the seed with a
//! failing test and you can replay it exactly:
//!
//! ```
//! use fhir_fake::r5::R5;
//! use fhir_fake::Generator;
//!
//! let a = Generator::<R5>::new(7).resource("Encounter")?;
//! let b = Generator::<R5>::new(7).resource("Encounter")?;
//! assert_eq!(a, b);
//! # Ok::<(), fhir_fake::Error>(())
//! ```
//!
//! Reproducibility is promised for a given version of this crate. A new
//! version may draw differently for the same seed (because the model or its
//! tables changed, or the walk improved); that is recorded in the changelog.
//!
//! ## Messages
//!
//! [`Generator::message`] builds a FHIR **message**: a `Bundle` of `type:
//! message` whose first entry is a `MessageHeader`, followed by its focus
//! resources, which the header references by `urn:uuid:` `fullUrl`.
//!
//! ```
//! use fhir_fake::r5::R5;
//! use fhir_fake::Generator;
//!
//! let mut generator = Generator::<R5>::new(1);
//! let bundle = generator.message_with(&["Patient", "Encounter"])?;
//! let json = serde_json::to_value(&bundle).unwrap();
//! assert_eq!(json["type"], "message");
//! assert_eq!(json["entry"][0]["resource"]["resourceType"], "MessageHeader");
//! assert_eq!(json["entry"].as_array().unwrap().len(), 3);
//! # Ok::<(), fhir_fake::Error>(())
//! ```
//!
//! ## Tuning
//!
//! [`Options`] controls how much of each resource is filled in — from
//! [`Options::minimal`] (only what FHIR requires) to [`Options::dense`]
//! (nearly everything, four levels deep):
//!
//! ```
//! use fhir_fake::r5::R5;
//! use fhir_fake::{Generator, Options};
//!
//! let mut sparse = Generator::<R5>::with_options(3, Options::minimal());
//! let mut dense = Generator::<R5>::with_options(3, Options::dense());
//! let small = serde_json::to_string(&sparse.resource("Patient")?).unwrap();
//! let large = serde_json::to_string(&dense.resource("Patient")?).unwrap();
//! assert!(small.len() < large.len());
//! # Ok::<(), fhir_fake::Error>(())
//! ```
//!
//! ## Releases and features
//!
//! Each FHIR release is a cargo feature that compiles that release's model:
//! `r2` (DSTU2), `r3` (STU3), `r4`, `r4b`, `r5` (the default) and `r6` (the
//! 6.0.0-ballot3 draft, off by default and outside the semver promise, as in
//! `fhir`). Each is re-exported here, so name a release by its marker type —
//! `fhir_fake::r4::R4`, `fhir_fake::r5::R5`, … — which implements
//! [`FakeRelease`]. Through the `fhir` facade (feature `fake`) the same
//! types are `fhir::r4::R4`, `fhir::r5::R5`, ….
//!
//! ## How it works
//!
//! The generator walks the release's compiled-in `meta` table — the same
//! per-element cardinality, type and binding facts the model's own validation
//! reads — so it covers every resource and datatype of every release with one
//! implementation, and follows the model when it changes. Two facts the table
//! lacks (which types are concrete resources, and which codes a `required`
//! value set accepts) come from tables `fhir-codegen` generates from the
//! specification into `src/tables/`. The module docs of the `generator`
//! source file walk through the four steps (walk, shape, mark, check).
//!
//! The `fhir` command-line tool (crate `fhir-cli`) puts all of this behind
//! `fhir fake`.
//!
//! ## Trademarks
//!
//! HL7®, and FHIR® are the registered trademarks of Health Level Seven
//! International and their use of these trademarks does not constitute an
//! endorsement by HL7.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![warn(missing_docs)]
// Long-form prose names algorithms and specifications (ChaCha8, FHIRPath)
// that are not code; backticking them would not help a reader.
#![allow(clippy::doc_markdown)]

#[cfg(not(any(
    feature = "r2",
    feature = "r3",
    feature = "r4",
    feature = "r4b",
    feature = "r5",
    feature = "r6"
)))]
compile_error!(
    "fhir-fake needs at least one FHIR release: enable one of the features r2, r3, r4, r4b, r5, r6"
);

mod error;
mod generator;
mod options;
mod primitive;
mod release;
mod rng;
mod tables;

pub use error::Error;
pub use generator::{Generator, SYNTHETIC_TAG_CODE, SYNTHETIC_TAG_SYSTEM};
pub use options::Options;
pub use release::{CodingSet, FakeRelease};

// The models being generated, so that naming a release needs no other
// dependency. The same crates the `fhir` facade re-exports: the types are one.
#[cfg(feature = "r2")]
pub use fhir_r2 as r2;
#[cfg(feature = "r3")]
pub use fhir_r3 as r3;
#[cfg(feature = "r4")]
pub use fhir_r4 as r4;
#[cfg(feature = "r4b")]
pub use fhir_r4b as r4b;
#[cfg(feature = "r5")]
pub use fhir_r5 as r5;
#[cfg(feature = "r6")]
pub use fhir_r6 as r6;
