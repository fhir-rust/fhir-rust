//! What can go wrong when generating.

use std::fmt;

/// Why a resource or message could not be generated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The release defines no concrete resource type of this name.
    ///
    /// Names are case-sensitive and release-specific: `ClinicalImpression`
    /// exists in R4 and R5 but became `ClinicalAssessment` in the R6 ballot.
    UnknownResourceType {
        /// The release asked, e.g. `"R4"`.
        release: &'static str,
        /// The name that was not found.
        name: String,
    },
    /// Every attempt produced an instance the model rejected.
    ///
    /// Each attempt is checked by deserializing into the release's typed
    /// `Resource` and running `Validate`; an attempt that fails either step is
    /// discarded and a fresh one drawn. This error means
    /// [`Options::max_attempts`](crate::Options::max_attempts) draws in a row
    /// failed, which for the shipped tables indicates a generator defect worth
    /// reporting. `reason` is the last failure.
    Exhausted {
        /// The resource type being generated.
        resource_type: String,
        /// How many attempts were made.
        attempts: usize,
        /// Why the last attempt was rejected.
        reason: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownResourceType { release, name } => {
                write!(f, "FHIR {release} has no resource type named {name:?}")
            }
            Self::Exhausted {
                resource_type,
                attempts,
                reason,
            } => write!(
                f,
                "no valid {resource_type} after {attempts} attempts; last rejection: {reason}"
            ),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_problem() {
        let unknown = Error::UnknownResourceType {
            release: "R4",
            name: "Patiant".into(),
        };
        assert_eq!(
            unknown.to_string(),
            "FHIR R4 has no resource type named \"Patiant\""
        );
        let exhausted = Error::Exhausted {
            resource_type: "Patient".into(),
            attempts: 3,
            reason: "x".into(),
        };
        assert!(
            exhausted
                .to_string()
                .starts_with("no valid Patient after 3 attempts")
        );
    }
}
