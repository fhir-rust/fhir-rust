//! What PostgreSQL cannot hold as given (`M14.33`), refused before any SQL runs.
//!
//! `text` and `jsonb` cannot contain U+0000. `numeric` and `jsonb` hold a
//! number written with an exponent in its plain form, however long that is.

use fhir_postgresql_map::ShredError;
use serde_json::Value;

/// The most digits the plain form of a number written with an exponent may have.
const MAX_PLAIN_DIGITS: i64 = 100;

/// The most digits a number written without one may have, inside what `numeric`
/// takes on either side of the point.
const MAX_DIGITS: i64 = 16_000;

/// Can `numeric` hold this JSON number at a reasonable length?
pub(crate) fn number_fits(text: &str) -> bool {
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((m, e)) => match e.parse::<i32>() {
            Ok(e) => (m, Some(i64::from(e))),
            Err(_) => return false,
        },
        None => (text, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |s: &str| {
        let n = s.bytes().filter(u8::is_ascii_digit).count();
        i64::try_from(n).unwrap_or(i64::MAX / 4)
    };
    let shift = exponent.unwrap_or(0);
    let plain = (digits(whole) + shift).max(1) + (digits(fraction) - shift).max(0);
    plain
        <= if exponent.is_some() {
            MAX_PLAIN_DIGITS
        } else {
            MAX_DIGITS
        }
}

/// Refuse a resource that holds something this engine cannot, by path. The value
/// is not echoed (`A7.11`).
pub(crate) fn check(resource: &Value) -> Result<(), ShredError> {
    at(resource, "")
}

fn at(v: &Value, path: &str) -> Result<(), ShredError> {
    let refuse = |msg: &str| Err(ShredError::at(path, format!("{msg} (M14.33)")));
    match v {
        Value::String(s) if s.contains('\0') => refuse("text contains U+0000"),
        Value::Number(n) if !number_fits(&n.to_string()) => {
            refuse("the number has too many digits when written without an exponent")
        }
        Value::Array(items) => items.iter().try_for_each(|item| at(item, path)),
        Value::Object(members) => members.iter().try_for_each(|(key, member)| {
            if key.contains('\0') {
                return refuse("a property name contains U+0000");
            }
            let below = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            at(member, &below)
        }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::number_fits;

    #[test]
    fn a_number_fits_by_the_length_of_its_plain_form() {
        for ok in [
            "0", "-0.0", "1.10", "6.02e23", "1e99", "1E+2", "1e-99", "0.5e-98",
        ] {
            assert!(number_fits(ok), "{ok}");
        }
        for bad in [
            "1e100",
            "-1e100",
            "1e-100",
            "1.5e-99",
            "1e131071",
            "1e99999999999999999999",
        ] {
            assert!(!number_fits(bad), "{bad}");
        }
        assert!(number_fits(&"9".repeat(16_000)));
        assert!(!number_fits(&"9".repeat(16_001)));
        assert!(!number_fits(&format!("0.{}", "1".repeat(16_000))));
    }
}
