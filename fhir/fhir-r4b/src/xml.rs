//! FHIR R4B XML serialization (feature `xml`).
//!
//! FHIR XML differs from JSON: a primitive is `<field value="…"/>`, an element's
//! `id` (and an extension's `url`) are XML attributes, complex elements nest, and
//! repeating elements are simply repeated. The conversion itself does not vary
//! by release and lives in [`::fhir_core::xml`]; this module binds it to the R4B
//! [`meta`](crate::r4b::meta) table.
//!
//! ```
//! use fhir::r4b::resources::Patient;
//! use fhir::r4b::xml::{to_xml, from_xml};
//!
//! let patient: Patient = serde_json::from_value(serde_json::json!({
//!     "resourceType": "Patient", "id": "pat-1", "active": true,
//!     "name": [{ "family": "Chalmers", "given": ["Peter"] }]
//! })).unwrap();
//!
//! let xml = to_xml(&patient, "Patient");
//! assert!(xml.contains("<active value=\"true\"/>"));
//!
//! let back: Patient = from_xml(&xml).unwrap();
//! assert_eq!(back, patient);
//! ```

use ::serde::Serialize;
use ::serde::de::DeserializeOwned;
use ::serde_json::Value;

use crate::r4b::meta;

pub use ::fhir_core::xml::XmlError;

/// Serialize a resource to a FHIR XML string, its elements and those of every
/// embedded resource in the order the specification lists them (R6.15).
#[must_use]
pub fn to_xml<T: Serialize>(resource: &T, resource_type: &str) -> String {
    ::fhir_core::xml::to_xml_with(resource, resource_type, declared_order)
}

/// As [`to_xml`], refusing a resource that XML cannot represent.
///
/// `to_xml` cannot fail, so it writes a `Narrative.div` that is not a
/// well-formed XHTML `<div>` as text, and leaves out `Narrative._div` (R6.17).
///
/// # Errors
/// Returns an error in either case, or if the resource does not serialize.
pub fn try_to_xml<T: Serialize>(resource: &T, resource_type: &str) -> Result<String, XmlError> {
    ::fhir_core::xml::try_to_xml_with(resource, resource_type, declared_order)
}

/// The element order of a resource held as JSON, from its typed form.
fn declared_order(value: &Value) -> Option<::fhir_core::xml::ElementOrder> {
    let resource = <crate::r4b::resources::Resource as ::serde::Deserialize>::deserialize(value);
    resource
        .ok()
        .map(|r| ::fhir_core::xml::ElementOrder::of(&r))
}

/// Parse a FHIR R4B XML string into a resource.
pub fn from_xml<T: DeserializeOwned>(xml: &str) -> Result<T, XmlError> {
    ::fhir_core::xml::from_xml(meta::elements(), xml)
}

/// Parse a FHIR R4B XML string into untyped JSON.
pub fn xml_to_value(xml: &str) -> Result<Value, XmlError> {
    ::fhir_core::xml::xml_to_value(meta::elements(), xml)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::r4b::resources::{Observation, Patient};

    fn roundtrip_patient(json: ::serde_json::Value) {
        let patient: Patient = ::serde_json::from_value(json).unwrap();
        let xml = to_xml(&patient, "Patient");
        let back: Patient =
            from_xml(&xml).unwrap_or_else(|e| panic!("from_xml failed: {e}\n{xml}"));
        assert_eq!(back, patient, "\nXML was:\n{xml}");
    }

    #[test]
    fn patient_roundtrips() {
        roundtrip_patient(::serde_json::json!({
            "resourceType": "Patient",
            "id": "pat-1",
            "active": true,
            "gender": "male",
            "birthDate": "1970-03-25",
            "name": [{ "family": "Chalmers", "given": ["Peter", "James"] }],
            "telecom": [{ "system": "phone", "value": "555" }]
        }));
    }

    #[test]
    fn primitive_written_as_value_attribute() {
        let patient: Patient = ::serde_json::from_value(::serde_json::json!({
            "resourceType": "Patient", "active": true
        }))
        .unwrap();
        let xml = to_xml(&patient, "Patient");
        assert!(xml.contains("<active value=\"true\"/>"), "{xml}");
        assert!(xml.contains("xmlns=\"http://hl7.org/fhir\""), "{xml}");
    }

    #[test]
    fn choice_element_roundtrips() {
        // Observation.value[x] — a choice — plus a required 1..1 code.
        let obs: Observation = ::serde_json::from_value(::serde_json::json!({
            "resourceType": "Observation",
            "status": "final",
            "code": { "text": "temp" },
            "valueString": "warm"
        }))
        .unwrap();
        let xml = to_xml(&obs, "Observation");
        let back: Observation = from_xml(&xml).unwrap_or_else(|e| panic!("{e}\n{xml}"));
        assert_eq!(back, obs, "\nXML was:\n{xml}");
    }
}
