//! Which FHIR® releases the generator can draw for, and what it needs from each.
//!
//! Every release crate already implements [`fhir_core::release::Release`], which
//! supplies its `meta` table and its `Resource` enum. [`FakeRelease`] adds
//! the three things generation needs on top:
//!
//! - the concrete resource types (from the generated tables, `src/tables/`),
//! - the codes each `required` value set accepts (likewise), and
//! - a way to run the model's own `Validate` on a typed resource.
//!
//! The trait is sealed: it is implemented once per release, here, for the
//! release's marker type (`fhir_fake::r4::R4`, `fhir_fake::r5::R5`, …), behind the
//! cargo feature of the same name.

use fhir_core::release::Release;
use fhir_core::validate::ValidationIssue;

mod private {
    /// Prevents implementations outside this crate: a release's tables are
    /// generated from its specification, not written by hand.
    pub trait Sealed {}
}

/// One entry of [`FakeRelease::coding_sets`]: a value-set URL and the
/// `(system, code)` pairs it lists.
pub type CodingSet = (&'static str, &'static [(&'static str, &'static str)]);

/// A FHIR release the generator can produce resources for.
///
/// Name one by its marker type when creating a
/// [`Generator`](crate::Generator):
///
/// ```
/// use fhir_fake::r5::R5;
/// use fhir_fake::{Generator, FakeRelease};
///
/// assert!(R5::resource_types().contains(&"Patient"));
/// let mut generator = Generator::<R5>::new(1);
/// let patient = generator.resource("Patient").unwrap();
/// # let _ = patient;
/// ```
pub trait FakeRelease: Release + private::Sealed + Sized {
    /// The coding system for the HL7 v3 `ActReason` code `HTEST` ("test health
    /// data"), which every generated resource carries in `meta.security`.
    ///
    /// HL7 moved the v3 code systems under `terminology.hl7.org` in R4; DSTU2
    /// and STU3 still name them under `hl7.org/fhir/v3/`.
    const ACT_REASON_SYSTEM: &'static str;

    /// Every concrete resource type the release defines, sorted by name.
    ///
    /// Abstract bases (`Resource`, `DomainResource`) are not included: they
    /// cannot be instantiated.
    fn resource_types() -> &'static [&'static str];

    /// The codes a `required` binding to `value_set` accepts.
    ///
    /// `value_set` is a canonical URL as the `meta` table carries it; a
    /// `|version` suffix is ignored. `None` means the codes cannot be listed
    /// from the release's definitions (`all-languages`, MIME types), or that
    /// no element is bound to the value set.
    ///
    /// ```
    /// use fhir_fake::r5::R5;
    /// use fhir_fake::FakeRelease;
    ///
    /// let codes = R5::codes("http://hl7.org/fhir/ValueSet/administrative-gender|5.0.0").unwrap();
    /// assert_eq!(codes, ["male", "female", "other", "unknown"]);
    /// assert!(R5::codes("http://example.org/ValueSet/nothing").is_none());
    /// ```
    #[must_use]
    fn codes(value_set: &str) -> Option<&'static [&'static str]> {
        let url = value_set.split('|').next().unwrap_or(value_set);
        let table = Self::value_sets();
        table
            .binary_search_by(|(key, _)| (*key).cmp(url))
            .ok()
            .and_then(|i| table.get(i))
            .map(|(_, codes)| *codes)
    }

    /// The release's whole value-set table, sorted by URL. Prefer
    /// [`codes`](Self::codes) for lookups.
    fn value_sets() -> &'static [(&'static str, &'static [&'static str])];

    /// The `(system, code)` pairs a `required` binding on a `Coding` or
    /// `CodeableConcept` to `value_set` accepts, when they can be listed. A
    /// `|version` suffix is ignored.
    #[must_use]
    fn codings(value_set: &str) -> Option<&'static [(&'static str, &'static str)]> {
        let url = value_set.split('|').next().unwrap_or(value_set);
        let table = Self::coding_sets();
        table
            .binary_search_by(|(key, _)| (*key).cmp(url))
            .ok()
            .and_then(|i| table.get(i))
            .map(|(_, codings)| *codings)
    }

    /// The release's whole table of bound codings, sorted by URL. Prefer
    /// [`codings`](Self::codings) for lookups.
    fn coding_sets() -> &'static [CodingSet];

    /// Run the model's `Validate` on a typed resource.
    fn validate(resource: &Self::Resource) -> Vec<ValidationIssue>;
}

/// Implement [`FakeRelease`] for one release, behind its feature.
macro_rules! random_release {
    ($feature:literal, $module:ident, $marker:ident, $act_reason:literal) => {
        #[cfg(feature = $feature)]
        impl private::Sealed for crate::$module::$marker {}

        #[cfg(feature = $feature)]
        impl FakeRelease for crate::$module::$marker {
            const ACT_REASON_SYSTEM: &'static str = $act_reason;

            fn resource_types() -> &'static [&'static str] {
                crate::tables::$module::RESOURCE_TYPES
            }

            fn value_sets() -> &'static [(&'static str, &'static [&'static str])] {
                crate::tables::$module::VALUE_SETS
            }

            fn coding_sets() -> &'static [CodingSet] {
                crate::tables::$module::CODINGS
            }

            fn validate(resource: &Self::Resource) -> Vec<ValidationIssue> {
                fhir_core::validate::Validate::validate(resource)
            }
        }
    };
}

random_release!("r2", r2, R2, "http://hl7.org/fhir/v3/ActReason");
random_release!("r3", r3, R3, "http://hl7.org/fhir/v3/ActReason");
random_release!(
    "r4",
    r4,
    R4,
    "http://terminology.hl7.org/CodeSystem/v3-ActReason"
);
random_release!(
    "r4b",
    r4b,
    R4B,
    "http://terminology.hl7.org/CodeSystem/v3-ActReason"
);
random_release!(
    "r5",
    r5,
    R5,
    "http://terminology.hl7.org/CodeSystem/v3-ActReason"
);
random_release!(
    "r6",
    r6,
    R6,
    "http://terminology.hl7.org/CodeSystem/v3-ActReason"
);
