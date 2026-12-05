//! `xml` and `client` reach every release the facade enables: with a release and
//! one of them on, `fhir::<release>::<module>` must exist. Compiling is the test.

// The imports are the assertion, so nothing uses them.
#![allow(unused_imports)]

#[cfg(all(feature = "r2", feature = "client"))]
use fhir::r2::client as _;
#[cfg(all(feature = "r2", feature = "xml"))]
use fhir::r2::xml as _;
#[cfg(all(feature = "r3", feature = "client"))]
use fhir::r3::client as _;
#[cfg(all(feature = "r3", feature = "xml"))]
use fhir::r3::xml as _;
#[cfg(all(feature = "r4", feature = "client"))]
use fhir::r4::client as _;
#[cfg(all(feature = "r4", feature = "xml"))]
use fhir::r4::xml as _;
#[cfg(all(feature = "r4b", feature = "client"))]
use fhir::r4b::client as _;
#[cfg(all(feature = "r4b", feature = "xml"))]
use fhir::r4b::xml as _;
#[cfg(all(feature = "r5", feature = "client"))]
use fhir::r5::client as _;
#[cfg(all(feature = "r5", feature = "xml"))]
use fhir::r5::xml as _;
#[cfg(all(feature = "r6", feature = "client"))]
use fhir::r6::client as _;
#[cfg(all(feature = "r6", feature = "xml"))]
use fhir::r6::xml as _;
