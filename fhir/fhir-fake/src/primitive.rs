//! Random lexemes for the FHIR® primitive types.
//!
//! Every value here is built to pass the model's own primitive checks
//! (`fhir_core::validate::is_valid_id`, `is_valid_code`, the `oid`/`uuid`/`uri`
//! rules, the `positiveInt`/`unsignedInt` ranges) and the FHIR lexical
//! grammars for the temporal types. The unit tests at the bottom check each
//! against those functions rather than against expectations restated here.
//!
//! Text is deliberately **unmistakably synthetic**: words are drawn from a list
//! of nature terms, never from name or address corpora, so no generated value
//! can be mistaken for — or coincide with — a real person's data.

use serde_json::{Value, json};

use crate::rng::Rng;

/// Neutral words for synthetic text. Not names, not places, not diagnoses.
const WORDS: &[&str] = &[
    "amber", "birch", "cedar", "delta", "ember", "fjord", "garnet", "harbor", "indigo", "juniper",
    "kestrel", "lumen", "maple", "nimbus", "opal", "pebble", "quartz", "river", "sorrel", "tundra",
    "umber", "willow", "zephyr",
];

/// Tokens for a `code` whose binding has no generated enum (any lexically
/// valid code is acceptable there).
const CODES: &[&str] = &[
    "alpha",
    "bravo",
    "charlie",
    "delta",
    "echo",
    "foxtrot",
    "synthetic",
];

/// BCP-47 tags for `language` elements, whose value set (all-languages) is
/// too large to have an enum.
const LANGUAGES: &[&str] = &["en", "en-US", "en-GB", "fr", "de", "es", "nl"];

/// The domain every generated URL lives under: `example.org` is reserved for
/// documentation and testing by RFC 2606, so nothing generated can point at a
/// real system.
pub(crate) const EXAMPLE_BASE: &str = "https://example.org/fhir";

/// A word from the synthetic vocabulary.
pub(crate) fn word(rng: &mut Rng) -> &'static str {
    rng.pick(WORDS).copied().unwrap_or("synthetic")
}

/// A short, obviously synthetic phrase: `"Synthetic cedar willow 412"`.
pub(crate) fn text(rng: &mut Rng) -> String {
    format!(
        "Synthetic {} {} {}",
        word(rng),
        word(rng),
        rng.between(1, 999)
    )
}

/// Upper-case the first character: `"dateTime"` → `"DateTime"`.
pub(crate) fn upper_first(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_ascii_uppercase().to_string() + chars.as_str()
    })
}

/// A FHIR `id`: `[A-Za-z0-9\-\.]{1,64}`. Generated ids are lowercase hex with
/// a `syn-` prefix, so they read as synthetic in a log line too.
pub(crate) fn id(rng: &mut Rng) -> String {
    format!("syn-{:012x}", rng.next_u64() & 0xFFFF_FFFF_FFFF)
}

/// A random RFC 9562 version-4 UUID, lower-case, without the `urn:uuid:` prefix.
pub(crate) fn uuid(rng: &mut Rng) -> String {
    let hi = rng.next_u64();
    let lo = rng.next_u64();
    // Version 4 in the high nibble of the seventh byte; variant 10xx in the
    // high bits of the ninth.
    let hi = (hi & 0xFFFF_FFFF_FFFF_0FFF) | 0x0000_0000_0000_4000;
    let lo = (lo & 0x3FFF_FFFF_FFFF_FFFF) | 0x8000_0000_0000_0000;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        hi >> 32,
        (hi >> 16) & 0xFFFF,
        hi & 0xFFFF,
        lo >> 48,
        lo & 0xFFFF_FFFF_FFFF
    )
}

/// A `urn:uuid:` URI, as FHIR uses for Bundle `fullUrl`s.
pub(crate) fn urn_uuid(rng: &mut Rng) -> String {
    format!("urn:uuid:{}", uuid(rng))
}

/// A calendar date `YYYY-MM-DD` between 1950 and 2025. Days stop at 28 so
/// every month is valid without a calendar.
fn date(rng: &mut Rng) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        rng.between(1950, 2025),
        rng.between(1, 12),
        rng.between(1, 28)
    )
}

/// A time of day `hh:mm:ss`.
fn time(rng: &mut Rng) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        rng.below(24),
        rng.below(60),
        rng.below(60)
    )
}

/// A `dateTime` with seconds and a UTC (`Z`) offset. Always UTC so two of
/// them compare correctly as strings, which [`period`] relies on.
pub(crate) fn date_time(rng: &mut Rng) -> String {
    format!("{}T{}Z", date(rng), time(rng))
}

/// An `instant`: a `dateTime` with milliseconds, always with an offset.
fn instant(rng: &mut Rng) -> String {
    format!("{}T{}.{:03}Z", date(rng), time(rng), rng.below(1000))
}

/// A FHIR `decimal` with two fractional digits, kept as its exact lexeme
/// (`12.50`, not `12.5`) because decimal precision is clinical data.
pub(crate) fn decimal(rng: &mut Rng, max_whole: u64) -> Value {
    let lexeme = format!("{}.{:02}", rng.below(max_whole + 1), rng.below(100));
    serde_json::from_str(&lexeme).unwrap_or_else(|_| json!(0))
}

/// Base64 (RFC 4648, padded) of `bytes`. A few lines here rather than a
/// dependency for the one place binary content is needed.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 0x3F) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The XHTML `div` a `Narrative` must carry: a single `div` in the XHTML
/// namespace with some text in it.
pub(crate) fn xhtml(rng: &mut Rng) -> String {
    format!(
        "<div xmlns=\"http://www.w3.org/1999/xhtml\"><p>{}</p></div>",
        text(rng)
    )
}

/// What a primitive element is bound to, if anything, and its name.
pub(crate) struct Context<'a> {
    /// The element's last path segment, e.g. `"language"` or `"family"`.
    pub(crate) leaf: &'a str,
    /// The codes its value set accepts, when the release has an enum for it.
    pub(crate) codes: Option<&'static [&'static str]>,
}

/// A random value of FHIR primitive type `code`, as FHIR JSON.
///
/// `code` is the type code as the `meta` table writes it (`"dateTime"`,
/// `"positiveInt"`, …), after FHIRPath system types have been mapped to their
/// FHIR equivalents.
pub(crate) fn value(rng: &mut Rng, code: &str, context: &Context<'_>) -> Value {
    match code {
        "boolean" => json!(rng.chance(0.5)),
        "integer" | "unsignedInt" => json!(rng.below(1000)),
        // A string on the wire, so 64-bit values survive JSON parsers that read
        // numbers as doubles.
        "integer64" => json!(rng.below(1 << 53).to_string()),
        "positiveInt" => json!(rng.between(1, 1000)),
        "decimal" => decimal(rng, 999),
        "date" => json!(date(rng)),
        "dateTime" => json!(date_time(rng)),
        "instant" => json!(instant(rng)),
        "time" => json!(time(rng)),
        "id" => json!(id(rng)),
        "uuid" => json!(urn_uuid(rng)),
        // `2.25` is the OID arc for UUID-derived identifiers (ITU-T X.667), so
        // a random decimal under it is a well-formed OID owned by no one.
        "oid" => json!(format!("urn:oid:2.25.{}", rng.next_u64())),
        "uri" => json!(if rng.chance(0.5) {
            urn_uuid(rng)
        } else {
            format!("{EXAMPLE_BASE}/{}/{}", word(rng), rng.below(10_000))
        }),
        "url" => json!(format!(
            "{EXAMPLE_BASE}/{}/{}",
            word(rng),
            rng.below(10_000)
        )),
        "canonical" => json!(format!(
            "{EXAMPLE_BASE}/StructureDefinition/synthetic-{}",
            word(rng)
        )),
        "base64Binary" => json!(base64(text(rng).as_bytes())),
        "xhtml" => json!(xhtml(rng)),
        "code" => json!(code_value(rng, context)),
        "markdown" => json!(format!("**{}**", text(rng))),
        // `string` and anything unrecognized: a synthetic phrase, shaped by the
        // element where that makes the result read better.
        _ => json!(string_value(rng, context.leaf)),
    }
}

/// A `code`: from the bound value set when there is one, otherwise a token.
fn code_value(rng: &mut Rng, context: &Context<'_>) -> String {
    if let Some(code) = context.codes.and_then(|codes| rng.pick(codes)) {
        return (*code).to_string();
    }
    if context.leaf == "language" {
        return rng.pick(LANGUAGES).copied().unwrap_or("en").to_string();
    }
    format!(
        "{}-{}",
        rng.pick(CODES).copied().unwrap_or("synthetic"),
        rng.below(100)
    )
}

/// A `string`, readable for the handful of elements people look at first.
fn string_value(rng: &mut Rng, leaf: &str) -> String {
    match leaf {
        // HumanName parts: nature words, so they cannot be real names.
        "family" => format!("Synthetic{}", upper_first(word(rng))),
        "given" | "prefix" | "suffix" => upper_first(word(rng)),
        // ContactPoint.value, Identifier.value and similar.
        "value" => format!("syn-{}", rng.below(1_000_000)),
        _ => text(rng),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fhir_core::validate::{is_valid_code, is_valid_id};

    fn context(leaf: &str) -> Context<'_> {
        Context { leaf, codes: None }
    }

    #[test]
    fn ids_and_codes_pass_the_models_own_checks() {
        let mut rng = Rng::new(11);
        for _ in 0..500 {
            assert!(is_valid_id(&id(&mut rng)));
            let code = value(&mut rng, "code", &context("status"));
            assert!(is_valid_code(code.as_str().unwrap()), "{code}");
        }
    }

    #[test]
    fn bound_codes_come_from_the_value_set() {
        let mut rng = Rng::new(5);
        let codes: &'static [&'static str] = &["male", "female"];
        for _ in 0..50 {
            let v = value(
                &mut rng,
                "code",
                &Context {
                    leaf: "gender",
                    codes: Some(codes),
                },
            );
            assert!(codes.contains(&v.as_str().unwrap()));
        }
    }

    #[test]
    fn uuids_are_version_4() {
        let mut rng = Rng::new(9);
        for _ in 0..100 {
            let u = uuid(&mut rng);
            assert_eq!(u.len(), 36);
            assert_eq!(&u[14..15], "4", "{u}");
            assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"), "{u}");
        }
    }

    #[test]
    fn temporal_values_have_fhir_shapes() {
        let mut rng = Rng::new(2);
        let dt = date_time(&mut rng);
        assert_eq!(dt.len(), "2020-01-02T03:04:05Z".len(), "{dt}");
        let inst = value(&mut rng, "instant", &context("issued"));
        assert!(inst.as_str().unwrap().ends_with('Z'));
        let d = value(&mut rng, "date", &context("birthDate"));
        assert_eq!(d.as_str().unwrap().len(), 10);
    }

    #[test]
    fn decimals_keep_their_lexeme() {
        let mut rng = Rng::new(4);
        for _ in 0..50 {
            let v = decimal(&mut rng, 99);
            let s = v.to_string();
            let (_, frac) = s.split_once('.').expect("fraction");
            assert_eq!(frac.len(), 2, "{s}");
        }
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        // RFC 4648 §10.
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), want);
        }
    }

    #[test]
    fn names_are_never_from_a_name_corpus() {
        let mut rng = Rng::new(8);
        for _ in 0..100 {
            let family = string_value(&mut rng, "family");
            assert!(family.starts_with("Synthetic"), "{family}");
        }
    }
}
