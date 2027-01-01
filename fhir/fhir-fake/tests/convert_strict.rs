//! `convert::strict` never hands out a document its target refuses: for every
//! pair of releases it either fails or the result validates there (audit
//! 2026-12-31, finding 14).
//!
//! It lives here because the generator is the one source of documents of every
//! resource type of every release. Run all pairs with
//! `cargo test -p fhir-fake --all-features`.

#![cfg(all(
    feature = "r2",
    feature = "r3",
    feature = "r4",
    feature = "r4b",
    feature = "r5",
    feature = "r6"
))]

use std::collections::BTreeMap;

use fhir_core::convert;
use fhir_fake::{FakeRelease, Generator, Options};
use serde_json::Value;

/// Documents of every resource type of `S`.
fn documents<S: FakeRelease>() -> Vec<Value> {
    let mut out = Vec::new();
    for (p, preset) in [Options::default(), Options::dense()]
        .into_iter()
        .enumerate()
    {
        for seed in 0..2 {
            let mut generator = Generator::<S>::with_options(seed * 2 + p as u64, preset);
            for name in S::resource_types() {
                let resource = generator.resource(name).expect("a valid resource");
                out.push(serde_json::to_value(&resource).expect("serializes"));
            }
        }
    }
    out
}

/// Convert every document into `T`, noting what `strict` let through and
/// should not have.
fn check<S: FakeRelease, T: FakeRelease>(
    documents: &[Value],
    failures: &mut BTreeMap<String, usize>,
) {
    let mut passed = 0_usize;
    for document in documents {
        let Ok(value) = convert::between::<S, T>(document).strict() else {
            continue;
        };
        passed += 1;
        let resource: T::Resource = match serde_json::from_value(value) {
            Ok(resource) => resource,
            Err(e) => {
                let key = format!("{} -> {}: does not parse: {e}", S::LABEL, T::LABEL);
                *failures.entry(key).or_default() += 1;
                continue;
            }
        };
        if let Some(issue) = T::validate(&resource).first() {
            let key = format!(
                "{} -> {}: {}: {}: {}",
                S::LABEL,
                T::LABEL,
                document["resourceType"],
                issue.path,
                issue.message
            );
            *failures.entry(key).or_default() += 1;
        }
    }
    // A converter that refused everything would pass the check above.
    assert!(
        passed > 0,
        "{} -> {}: strict let nothing through",
        S::LABEL,
        T::LABEL
    );
}

fn from<S: FakeRelease>(failures: &mut BTreeMap<String, usize>) {
    let documents = documents::<S>();
    macro_rules! into {
        ($($module:ident::$marker:ident),+) => {$(
            if S::LABEL != <fhir_fake::$module::$marker as fhir_core::release::Release>::LABEL {
                check::<S, fhir_fake::$module::$marker>(&documents, failures);
            }
        )+};
    }
    into!(r2::R2, r3::R3, r4::R4, r4b::R4B, r5::R5, r6::R6);
}

#[test]
fn strict_fails_or_the_result_validates_for_every_pair_of_releases() {
    let mut failures = BTreeMap::new();
    from::<fhir_fake::r2::R2>(&mut failures);
    from::<fhir_fake::r3::R3>(&mut failures);
    from::<fhir_fake::r4::R4>(&mut failures);
    from::<fhir_fake::r4b::R4B>(&mut failures);
    from::<fhir_fake::r5::R5>(&mut failures);
    from::<fhir_fake::r6::R6>(&mut failures);
    let total = failures
        .values()
        .try_fold(0usize, |sum, n| sum.checked_add(*n))
        .expect("the count fits");
    let listed: Vec<String> = failures
        .iter()
        .take(60)
        .map(|(failure, n)| format!("{n}x {failure}"))
        .collect();
    assert!(
        failures.is_empty(),
        "strict passed {total} documents that are not valid ({} kinds):\n{}",
        failures.len(),
        listed.join("\n")
    );
}
