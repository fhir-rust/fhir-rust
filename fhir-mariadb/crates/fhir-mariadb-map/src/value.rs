//! Leaf encoding: lossless decomposition of arbitrary JSON subtrees into
//! (path, typed value) rows and back. Used for extension content and for
//! type-recursion spill (`_ext` and `_deep` tables).
//!
//! A leaf path is dotted; object keys appear verbatim and array positions
//! appear as 0-based decimal segments: `valueCodeableConcept.coding.0.code`.
//! FHIR JSON keys are element names and never all-digits, which keeps the
//! encoding unambiguous (enforced at shred time).

use serde_json::{Map, Value};

use crate::error::ShredError;

/// The JSON number a stored text image spells, keeping its digits (`M3.6`).
///
/// An image that is not a JSON number is corrupt storage. It is refused, and
/// the value is not echoed in the error (`A7.11`).
pub(crate) fn number(text: &str) -> Result<serde_json::Number, ShredError> {
    text.parse()
        .map_err(|_| ShredError::integrity("bad numeric image"))
}

/// A typed leaf value. `Num` keeps the lexical form.
#[derive(Debug, Clone, PartialEq)]
pub enum LeafVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
}

impl LeafVal {
    /// (v_kind, v_text, v_num, v_bool) column images.
    pub fn cols(&self) -> (char, Option<&str>, Option<&str>, Option<bool>) {
        match self {
            LeafVal::Null => ('z', None, None, None),
            LeafVal::Bool(b) => ('b', None, None, Some(*b)),
            LeafVal::Num(s) => ('n', Some(s), Some(s), None),
            LeafVal::Str(s) => ('s', Some(s), None, None),
        }
    }

    pub fn from_cols(kind: &str, text: Option<&str>) -> Result<Self, ShredError> {
        match kind {
            "z" => Ok(LeafVal::Null),
            "b" => match text {
                Some("true") => Ok(LeafVal::Bool(true)),
                Some("false") => Ok(LeafVal::Bool(false)),
                _ => Err(ShredError::integrity("bad boolean leaf")),
            },
            "n" => text
                .map(|t| LeafVal::Num(t.to_string()))
                .ok_or_else(|| ShredError::integrity("numeric leaf without text")),
            "s" => text
                .map(|t| LeafVal::Str(t.to_string()))
                .ok_or_else(|| ShredError::integrity("string leaf without text")),
            other => Err(ShredError::integrity(format!(
                "unknown leaf kind {other:?}"
            ))),
        }
    }

    fn to_json(&self) -> Result<Value, ShredError> {
        Ok(match self {
            LeafVal::Null => Value::Null,
            LeafVal::Bool(b) => Value::Bool(*b),
            LeafVal::Num(s) => Value::Number(number(s)?),
            LeafVal::Str(s) => Value::String(s.clone()),
        })
    }

    /// For boolean leaves the stored image lives in v_bool; reconstructing
    /// callers read it back as text "true"/"false" via SQL casts.
    fn from_json(v: &Value) -> Option<Self> {
        match v {
            Value::Null => Some(LeafVal::Null),
            Value::Bool(b) => Some(LeafVal::Bool(*b)),
            Value::Number(n) => Some(LeafVal::Num(n.to_string())),
            Value::String(s) => Some(LeafVal::Str(s.clone())),
            _ => None,
        }
    }
}

/// Decompose a JSON value into leaf rows. `skip_top_key` drops one top-level
/// object key (used to omit an extension's `url`, which is stored in its own
/// column).
pub fn flatten(
    v: &Value,
    at: &str,
    skip_top_key: Option<&str>,
) -> Result<Vec<(String, LeafVal)>, ShredError> {
    let mut out = Vec::new();
    flatten_into(v, at, String::new(), skip_top_key, &mut out)?;
    if out.is_empty() {
        return Err(ShredError::at(at, "empty value"));
    }
    Ok(out)
}

fn flatten_into(
    v: &Value,
    at: &str,
    prefix: String,
    skip_top_key: Option<&str>,
    out: &mut Vec<(String, LeafVal)>,
) -> Result<(), ShredError> {
    match v {
        Value::Object(m) => {
            if m.is_empty() {
                return Err(ShredError::at(at, "empty object"));
            }
            for (k, val) in m {
                if prefix.is_empty() && skip_top_key == Some(k.as_str()) {
                    continue;
                }
                if k.chars().all(|c| c.is_ascii_digit()) {
                    return Err(ShredError::at(at, format!("all-digit object key {k:?}")));
                }
                if k.contains('.') {
                    return Err(ShredError::at(at, format!("dotted object key {k:?}")));
                }
                let p = join(&prefix, k);
                flatten_into(val, at, p, None, out)?;
            }
            Ok(())
        }
        Value::Array(a) => {
            if a.is_empty() {
                return Err(ShredError::at(at, "empty array"));
            }
            for (i, item) in a.iter().enumerate() {
                let p = join(&prefix, &i.to_string());
                flatten_into(item, at, p, None, out)?;
            }
            Ok(())
        }
        scalar => {
            let leaf = LeafVal::from_json(scalar).expect("scalar");
            out.push((prefix, leaf));
            Ok(())
        }
    }
}

fn join(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else {
        format!("{prefix}.{seg}")
    }
}

/// Rebuild a JSON value from leaf rows produced by [`flatten`].
pub fn unflatten(leaves: &[(String, LeafVal)]) -> Result<Value, ShredError> {
    if leaves.is_empty() {
        return Err(ShredError::integrity("no leaves to unflatten"));
    }
    if leaves.len() == 1 && leaves[0].0.is_empty() {
        return leaves[0].1.to_json();
    }
    let mut root = Value::Object(Map::new());
    for (path, leaf) in leaves {
        if path.is_empty() {
            return Err(ShredError::integrity("mixed root and nested leaves"));
        }
        insert_at(&mut root, path, leaf.to_json()?)?;
    }
    Ok(root)
}

fn insert_at(root: &mut Value, path: &str, val: Value) -> Result<(), ShredError> {
    let segs: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        let is_index = seg.chars().all(|c| c.is_ascii_digit());
        if is_index {
            let idx: usize = seg
                .parse()
                .map_err(|_| ShredError::integrity("bad leaf index"))?;
            if !cur.is_array() {
                match cur {
                    Value::Object(m) if m.is_empty() => *cur = Value::Array(Vec::new()),
                    _ => {
                        return Err(ShredError::integrity(format!(
                            "leaf path {path:?} mixes object and array"
                        )));
                    }
                }
            }
            let arr = cur.as_array_mut().expect("array");
            while arr.len() <= idx {
                arr.push(Value::Object(Map::new()));
            }
            if last {
                arr[idx] = val;
                return Ok(());
            }
            cur = &mut arr[idx];
        } else {
            if !cur.is_object() {
                return Err(ShredError::integrity(format!(
                    "leaf path {path:?} mixes object and array"
                )));
            }
            let map = cur.as_object_mut().expect("object");
            if last {
                map.insert(seg.to_string(), val);
                return Ok(());
            }
            cur = map
                .entry(seg.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
        }
    }
    Ok(())
}

/// Derived sort value for a FHIR date: the first day of the stated period.
/// Returns None (and the caller stores no sort value) if the lexical form is
/// not a valid FHIR calendar date.
pub fn date_sort(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let y = parse_u32(b, 0, 4)?;
    match b.len() {
        4 => Some(format!("{s}-01-01")),
        7 if b[4] == b'-' => {
            let m = parse_u32(b, 5, 2)?;
            (1..=12).contains(&m).then(|| format!("{s}-01"))
        }
        10 if b[4] == b'-' && b[7] == b'-' => {
            let m = parse_u32(b, 5, 2)?;
            let d = parse_u32(b, 8, 2)?;
            let last = days_in_month(y, m);
            (last != 0 && (1..=last).contains(&d)).then(|| s.to_string())
        }
        _ => None,
    }
}

/// Whether `s` is a valid FHIR® `instant` (`YYYY-MM-DDThh:mm:ss(.digits)?(Z|[+-]hh:mm)`).
///
/// Unlike `dateTime`, an `instant` cannot be partial: full date, time to at
/// least seconds, and an explicit timezone offset (`Z` or `±00:00`..`±14:00`)
/// are all required (`V9.1a`, **F-190**).
#[must_use]
pub fn is_instant(s: &str) -> bool {
    let Some((date, time)) = s.split_once('T') else {
        return false;
    };
    if date.len() != 10 || date.starts_with("0000") || date_sort(date).is_none() {
        return false;
    }
    if valid_time_tail(time) != Some(true) {
        return false;
    }
    // FHIR instant caps numeric timezone offsets at ±14:00.
    if let Some(sign_pos) = time.bytes().rposition(|b| matches!(b, b'+' | b'-')) {
        let b = time.as_bytes();
        let Some(oh) = parse_u32(b, sign_pos + 1, 2) else {
            return false;
        };
        let Some(om) = parse_u32(b, sign_pos + 4, 2) else {
            return false;
        };
        if oh > 14 || (oh == 14 && om > 0) {
            return false;
        }
    }
    true
}

/// Derived sort value for a FHIR dateTime/instant: the starting instant,
/// UTC-assumed when no offset is present.
pub fn datetime_sort(s: &str) -> Option<String> {
    if s.len() <= 10 {
        return date_sort(s).map(|d| format!("{d}T00:00:00Z"));
    }
    // Full dateTime: YYYY-MM-DDThh:mm:ss(.digits)?(Z|±hh:mm)?
    let (date, time) = s.split_once('T')?;
    if date.len() != 10 {
        return None;
    }
    date_sort(date)?;
    let has_offset = valid_time_tail(time)?;
    Some(match (date, minutes_from_midnight_utc(time)?) {
        // The years 0001 to 9999 are all the engines hold, and an offset or a
        // leap second can leave them. Such an instant sorts at the edge (M3.6d).
        ("0001-01-01", ..0) => "0001-01-01T00:00:00Z".into(),
        ("9999-12-31", 1440..) => "9999-12-31T23:59:59.999999Z".into(),
        _ if has_offset => s.to_string(),
        _ => format!("{s}Z"),
    })
}

/// The minute, counted from midnight of the written date, that a valid time
/// falls in once its offset is applied. A leap second is in the next minute.
fn minutes_from_midnight_utc(time: &str) -> Option<i32> {
    let b = time.as_bytes();
    let minutes = |at: usize| {
        let hm = parse_u32(b, at, 2)? * 60 + parse_u32(b, at + 3, 2)?;
        i32::try_from(hm).ok()
    };
    let leap = i32::from(b.get(6..8) == Some(b"60"));
    let offset = match b.iter().rposition(|c| matches!(c, b'+' | b'-')) {
        Some(at) if b[at] == b'+' => minutes(at + 1)?,
        Some(at) => -minutes(at + 1)?,
        None => 0,
    };
    Some(minutes(0)? + leap - offset)
}

fn parse_u32(b: &[u8], start: usize, len: usize) -> Option<u32> {
    let slice = b.get(start..start + len)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(slice).ok()?.parse().ok()
}

fn is_leap_year(y: u32) -> bool {
    (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400)
}

fn days_in_month(y: u32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(y) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Validate `HH:MM:SS(.digits)?(Z|[+-]HH:MM)?`, returning `Some(has_offset)`.
fn valid_time_tail(time: &str) -> Option<bool> {
    let b = time.as_bytes();
    let hh = parse_u32(b, 0, 2)?;
    if hh > 23 || b.get(2) != Some(&b':') {
        return None;
    }
    let mm = parse_u32(b, 3, 2)?;
    if mm > 59 || b.get(5) != Some(&b':') {
        return None;
    }
    let ss = parse_u32(b, 6, 2)?;
    if ss > 60 {
        return None;
    }
    let mut pos = 8;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == frac_start {
            return None;
        }
    }
    match b.get(pos) {
        None => Some(false),
        Some(b'Z') if pos + 1 == b.len() => Some(true),
        Some(b'+' | b'-') if pos + 6 == b.len() && b.get(pos + 3) == Some(&b':') => {
            let oh = parse_u32(b, pos + 1, 2)?;
            let om = parse_u32(b, pos + 4, 2)?;
            (oh <= 23 && om <= 59).then_some(true)
        }
        _ => None,
    }
}

/// A parsed FHIR reference string.
pub enum ParsedRef {
    /// "Type/id" with a known-looking type segment.
    Relative { rtype: String, rid: String },
    /// Anything else (absolute URL, urn:, "#fragment", version-specific).
    Other(String),
}

pub fn parse_reference(s: &str) -> ParsedRef {
    if !s.contains("://") && !s.starts_with('#') && !s.starts_with("urn:") {
        let parts: Vec<&str> = s.split('/').collect();
        if parts.len() == 2
            && parts[0]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            && !parts[0].is_empty()
            && !parts[1].is_empty()
        {
            return ParsedRef::Relative {
                rtype: parts[0].to_string(),
                rid: parts[1].to_string(),
            };
        }
    }
    ParsedRef::Other(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flatten_roundtrip() {
        let v = json!({
            "coding": [
                {"system": "http://loinc.org", "code": "1234-5"},
                {"system": "http://snomed.info/sct", "code": "271649006", "userSelected": true}
            ],
            "text": "Systolic"
        });
        let leaves = flatten(&v, "x", None).unwrap();
        let back = unflatten(&leaves).unwrap();
        assert_eq!(v, back);
    }

    #[test]
    fn flatten_scalar_and_nulls() {
        let v: Value = serde_json::from_str(r#"{"a": [null, {"b": 1.50}]}"#).unwrap();
        let leaves = flatten(&v, "x", None).unwrap();
        let back = unflatten(&leaves).unwrap();
        assert_eq!(back["a"][0], Value::Null);
        assert_eq!(back["a"][1]["b"].to_string(), "1.50");
    }

    #[test]
    fn date_sorts() {
        assert_eq!(date_sort("2026").as_deref(), Some("2026-01-01"));
        assert_eq!(date_sort("2026-07").as_deref(), Some("2026-07-01"));
        assert_eq!(date_sort("2026-07-23").as_deref(), Some("2026-07-23"));
        assert_eq!(date_sort("julio"), None);
        assert_eq!(
            datetime_sort("2026-07").as_deref(),
            Some("2026-07-01T00:00:00Z")
        );
        assert_eq!(
            datetime_sort("2026-07-23T10:00:00").as_deref(),
            Some("2026-07-23T10:00:00Z")
        );
        assert_eq!(
            datetime_sort("2026-07-23T10:00:00+02:00").as_deref(),
            Some("2026-07-23T10:00:00+02:00")
        );
    }

    /// M3.6d: no sort image is outside the years 0001 to 9999.
    #[test]
    fn an_instant_outside_the_years_an_engine_holds_sorts_at_the_edge() {
        const FIRST: &str = "0001-01-01T00:00:00Z";
        const LAST: &str = "9999-12-31T23:59:59.999999Z";
        for (written, sort) in [
            ("0001-01-01T00:00:00+00:01", FIRST),
            ("0001-01-01T13:59:59.9+14:00", FIRST),
            ("0001-01-01T14:00:00+14:00", "0001-01-01T14:00:00+14:00"),
            ("0001-01-01T00:00:00-14:00", "0001-01-01T00:00:00-14:00"),
            ("9999-12-31T23:59:00-00:01", LAST),
            ("9999-12-31T12:00:00-12:00", LAST),
            ("9999-12-31T23:59:60Z", LAST),
            ("9999-12-31T23:59:60", LAST),
            ("9999-12-31T11:59:59-12:00", "9999-12-31T11:59:59-12:00"),
            ("9999-12-31T23:59:59+14:00", "9999-12-31T23:59:59+14:00"),
            ("9998-12-31T23:59:59-12:00", "9998-12-31T23:59:59-12:00"),
        ] {
            assert_eq!(datetime_sort(written).as_deref(), Some(sort), "{written}");
        }
    }

    #[test]
    fn reference_parse() {
        match parse_reference("Patient/123") {
            ParsedRef::Relative { rtype, rid } => {
                assert_eq!(rtype, "Patient");
                assert_eq!(rid, "123");
            }
            _ => panic!(),
        }
        assert!(matches!(
            parse_reference("http://x/Patient/1"),
            ParsedRef::Other(_)
        ));
        assert!(matches!(parse_reference("#p1"), ParsedRef::Other(_)));
        assert!(matches!(
            parse_reference("Patient/123/_history/2"),
            ParsedRef::Other(_)
        ));
    }

    #[test]
    fn a_numeric_image_keeps_its_digits_or_is_refused() {
        for image in [
            "0",
            "-0",
            "-0.0",
            "42",
            "1.50",
            "0.00010",
            "18446744073709551616",
            "3.141592653589793238462643383279",
            "1e+400",
        ] {
            assert_eq!(number(image).unwrap().to_string(), image);
        }
        for image in ["", " 1", "1 ", ".5", "+1", "01", "1.", "NaN", "1,5", "{}"] {
            assert!(number(image).is_err(), "{image:?}");
        }
    }

    #[test]
    fn leaf_cols_flatten_unflatten_and_date_error_paths() {
        assert_eq!(LeafVal::Null.cols(), ('z', None, None, None));
        assert_eq!(LeafVal::Bool(true).cols(), ('b', None, None, Some(true)));
        assert_eq!(
            LeafVal::Num("1.5".into()).cols(),
            ('n', Some("1.5"), Some("1.5"), None)
        );
        assert_eq!(
            LeafVal::Str("hi".into()).cols(),
            ('s', Some("hi"), None, None)
        );

        assert_eq!(LeafVal::from_cols("z", None).unwrap(), LeafVal::Null);
        assert_eq!(
            LeafVal::from_cols("b", Some("true")).unwrap(),
            LeafVal::Bool(true)
        );
        assert_eq!(
            LeafVal::from_cols("b", Some("false")).unwrap(),
            LeafVal::Bool(false)
        );
        assert!(LeafVal::from_cols("b", Some("nope")).is_err());
        assert_eq!(
            LeafVal::from_cols("n", Some("42")).unwrap(),
            LeafVal::Num("42".into())
        );
        assert!(LeafVal::from_cols("n", None).is_err());
        assert_eq!(
            LeafVal::from_cols("s", Some("x")).unwrap(),
            LeafVal::Str("x".into())
        );
        assert!(LeafVal::from_cols("s", None).is_err());
        assert!(LeafVal::from_cols("?", None).is_err());

        assert!(LeafVal::from_json(&serde_json::json!({})).is_none());

        assert!(flatten(&serde_json::json!({}), "a", None).is_err());
        assert!(flatten(&serde_json::json!({"url": "u"}), "a", Some("url")).is_err());
        assert!(flatten(&serde_json::json!({"123": "x"}), "a", None).is_err());
        assert!(flatten(&serde_json::json!({"a.b": "x"}), "a", None).is_err());
        assert!(flatten(&serde_json::json!([]), "a", None).is_err());

        assert!(unflatten(&[]).is_err());
        assert_eq!(
            unflatten(&[(String::new(), LeafVal::Str("scalar".into()))]).unwrap(),
            Value::String("scalar".into())
        );
        assert!(
            unflatten(&[
                ("a".into(), LeafVal::Str("1".into())),
                (String::new(), LeafVal::Str("2".into())),
            ])
            .is_err()
        );
        assert!(unflatten(&[("999999999999999999999999".into(), LeafVal::Null)]).is_err());
        assert!(
            unflatten(&[
                ("x".into(), LeafVal::Str("1".into())),
                ("0".into(), LeafVal::Str("2".into())),
            ])
            .is_err()
        );
        assert!(
            unflatten(&[
                ("0".into(), LeafVal::Str("1".into())),
                ("x".into(), LeafVal::Str("2".into())),
            ])
            .is_err()
        );

        assert!(date_sort("2024-02-29").is_some());
        assert!(date_sort("2023-02-29").is_none());
        assert!(date_sort("2024-04-30").is_some());
        assert!(date_sort("2024-13-01").is_none());
        assert!(date_sort("2024-1").is_none());
        assert!(datetime_sort("2024-1T10:00:00Z").is_none());
        assert!(datetime_sort("2024-01-01T25:00:00Z").is_none());
        assert!(datetime_sort("2024-01-01T10:60:00Z").is_none());
        assert!(datetime_sort("2024-01-01T10:00:61Z").is_none());
        assert!(datetime_sort("2024-01-01T10:00:00.123Z").is_some());
        assert!(datetime_sort("2024-01-01T10:00:00.Z").is_none());
        assert!(datetime_sort("2024-01-01T10:00:00+99:00").is_none());
        assert!(datetime_sort("2024-01-01T10:00:00X").is_none());
    }
}
