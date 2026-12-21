//! How densely and deeply the generator populates a resource.

/// Generation settings: how much of each resource to fill in.
///
/// Required elements (minimum cardinality ≥ 1) are always present, at any
/// depth. These settings govern only the optional ones.
///
/// ```
/// use fhir_fake::Options;
///
/// // Mostly-empty resources: little beyond what FHIR requires.
/// let sparse = Options::minimal();
/// assert_eq!(sparse.fill, 0.0);
///
/// // Busy ones, built up from the default.
/// let dense = Options::default().with_fill(0.8).with_max_depth(4);
/// assert_eq!(dense.max_depth, 4);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// The probability, `0.0..=1.0`, that each optional element is
    /// populated. `0.0` writes only what FHIR requires; `1.0` writes every
    /// optional element down to [`max_depth`](Self::max_depth).
    ///
    /// Extensions and element `id`s are populated at a quarter of this rate
    /// and narratives at half, so dense resources stay readable.
    pub fill: f64,
    /// How many levels of complex values (backbone elements and datatypes)
    /// optional elements are considered at. Below this, only required elements
    /// are written, which is what keeps recursive structures such as
    /// `Questionnaire.item.item` finite.
    pub max_depth: usize,
    /// The most entries a repeating (`0..*`/`1..*`) element gets. Each
    /// populated repeating element gets between its minimum (at least one) and
    /// this many. Values above [`MAX_REPEAT`](Self::MAX_REPEAT) count as it.
    pub max_repeat: usize,
    /// How many draws to make before giving up on one resource. Every draw is
    /// deserialized into the typed model and validated; one that fails is
    /// discarded. See [`Error::Exhausted`](crate::Error::Exhausted).
    pub max_attempts: usize,
}

impl Default for Options {
    /// Moderately filled: about a third of optional elements, three levels
    /// deep, up to three entries per repeating element.
    fn default() -> Self {
        Self {
            fill: 0.35,
            max_depth: 3,
            max_repeat: 3,
            max_attempts: 64,
        }
    }
}

impl Options {
    /// The largest [`max_repeat`](Self::max_repeat) the generator honours.
    pub const MAX_REPEAT: usize = 1000;

    /// Only what FHIR requires: no optional element is ever populated.
    #[must_use]
    pub fn minimal() -> Self {
        Self {
            fill: 0.0,
            max_repeat: 1,
            ..Self::default()
        }
    }

    /// Nearly everything, four levels deep.
    #[must_use]
    pub fn dense() -> Self {
        Self {
            fill: 0.9,
            max_depth: 4,
            ..Self::default()
        }
    }

    /// Set [`fill`](Self::fill), clamped to `0.0..=1.0` (a NaN becomes `0.0`).
    #[must_use]
    pub fn with_fill(self, fill: f64) -> Self {
        let fill = if fill.is_nan() {
            0.0
        } else {
            fill.clamp(0.0, 1.0)
        };
        Self { fill, ..self }
    }

    /// Set [`max_depth`](Self::max_depth).
    #[must_use]
    pub fn with_max_depth(self, max_depth: usize) -> Self {
        Self { max_depth, ..self }
    }

    /// Set [`max_repeat`](Self::max_repeat), clamped to
    /// `1..=`[`MAX_REPEAT`](Self::MAX_REPEAT).
    #[must_use]
    pub fn with_max_repeat(self, max_repeat: usize) -> Self {
        Self {
            max_repeat: max_repeat.clamp(1, Self::MAX_REPEAT),
            ..self
        }
    }

    /// Set [`max_attempts`](Self::max_attempts), at least one.
    #[must_use]
    pub fn with_max_attempts(self, max_attempts: usize) -> Self {
        Self {
            max_attempts: max_attempts.max(1),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setters_clamp() {
        let o = Options::default()
            .with_fill(7.0)
            .with_max_repeat(0)
            .with_max_attempts(0);
        assert_eq!(o.fill, 1.0);
        assert_eq!(o.max_repeat, 1);
        assert_eq!(o.max_attempts, 1);
        let huge = Options::default().with_max_repeat(usize::MAX);
        assert_eq!(huge.max_repeat, Options::MAX_REPEAT);
        assert_eq!(Options::default().with_fill(f64::NAN).fill, 0.0);
        assert_eq!(Options::default().with_fill(-1.0).fill, 0.0);
    }
}
