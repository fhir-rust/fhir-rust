//! Converting a resource from one FHIR release to another, saying what was
//! lost.
//!
//! The releases do not share model types, and they never will: an R3, R4 and R5
//! `Patient` disagree about enough that a common type would either accept data
//! no release permits or silently drop data a release requires (spec 12,
//! R12.4). So this module does not convert *types*. It converts the **wire
//! form** — a `serde_json::Value` — from the shape one release's model accepts
//! into the shape another's does, and it returns a [`LossReport`] naming
//! everything it had to change or discard.
//!
//! That report is the point. "Serialize to JSON and see what the target
//! refuses" already worked; what it could not tell you is *what* it refused, or
//! that it refused anything at all — serde reports the first error and stops,
//! and a field the target simply does not have is not an error, it is silence.
//! Cross-version exchange is routine in national deployments, and a conversion
//! whose losses are invisible is worse than one that fails.
//!
//! # What it is driven by
//!
//! Both releases' [`ElementMeta`] tables, which are generated from the official
//! `ElementDefinition`s, and the target's list of the codes each `required`
//! value set admits ([`Release::required_codes`]). Nothing here is a hand-written rule about a particular
//! resource, so the layer does not rot as releases are added: `fhir-r6`
//! became convertible by existing, not by anyone editing this file.
//!
//! The consequence worth stating plainly: this is a **structural** conversion.
//! It knows that R4 `Observation` has no `bodyStructure`, that R3
//! `Observation.value[x]` admits `Attachment` where R4 does not, and that
//! `Bundle.entry` repeats in both. It does *not* know that R3's
//! `MedicationRequest.requester.agent` became R4's `MedicationRequest.requester`
//! — that is a semantic remapping, and inventing one here would be exactly the
//! silent data-mangling the type split exists to prevent. Such elements are
//! reported as [`LossKind::ElementRemoved`], which is honest: this layer did not
//! carry them over.
//!
//! # Using it
//!
//! ```
//! use fhir::convert;
//! use fhir::r5::R5;
//! use serde_json::json;
//!
//! let patient = json!({
//!     "resourceType": "Patient",
//!     "id": "example",
//!     "active": true,
//! });
//!
//! // Converting a release to itself is the degenerate case, and it is lossless.
//! let out = convert::between::<R5, R5>(&patient);
//! assert!(out.report.is_lossless(), "{}", out.report);
//! assert_eq!(out.value, patient);
//! ```
//!
//! Across releases it is not lossless, and the report is how you find out what
//! it cost. `Patient.animal` existed in R3 and was removed in R4:
//!
//! ```ignore
//! // Requires `--features "r3 r4"`; see tests/convert_releases.rs.
//! use fhir::{convert, r3::R3, r4::R4};
//! use serde_json::json;
//!
//! let r3_patient = json!({
//!     "resourceType": "Patient",
//!     "animal": { "species": { "text": "canine" } },
//! });
//!
//! let out = convert::between::<R3, R4>(&r3_patient);
//! assert!(out.value.get("animal").is_none());
//! assert!(out.report.iter().any(|l| l.path == "Patient.animal"));
//! ```

use ::serde_json::{Map, Value};

use crate::meta::{self, ElementMeta};
use crate::release::Release;
use crate::temporal::DateParts;
use crate::validate;

/// Why a piece of the source did not survive the conversion unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LossKind {
    /// The target release has no element at this path. The value was dropped.
    ElementRemoved,
    /// The target release has no such resource type. The resource was dropped.
    ResourceRemoved,
    /// The document is not a resource: it has no `resourceType` to convert by.
    /// Serializing a bare resource struct rather than the release's `Resource`
    /// enum produces exactly this, because the tag lives on the enum. So does a
    /// `resourceType` naming a datatype or an abstract base.
    NotAResource,
    /// A `value[x]` variant whose type the target's choice does not allow. The
    /// value was dropped.
    ChoiceVariantUnsupported,
    /// The element repeats in the source and does not in the target. Everything
    /// after the first entry was dropped.
    CardinalityNarrowed,
    /// The element's JSON kind differs between the releases — a string became a
    /// number, or a primitive became a complex type — so the value cannot be
    /// carried across as it stands. It was dropped.
    TypeChanged,
    /// The target requires this element (`min >= 1`) and the converted resource
    /// does not have it. Nothing was dropped; the result will not validate.
    RequiredMissing,
    /// The target binds this element to a *different* value set with `required`
    /// strength, so the code carried over may not be a legal value there, or
    /// the target's list of codes for its value set does not have this one. The
    /// value was kept.
    BindingChanged,
    /// The target types this element as a different primitive, and the value
    /// is not a legal one of it: an element `id` holding a space, read by a
    /// release that types it `id`. The value was kept, and the result will not
    /// validate.
    ValueInvalid,
}

impl LossKind {
    /// Whether the loss discarded data, as opposed to reporting a problem with
    /// data that was kept.
    ///
    /// [`RequiredMissing`](Self::RequiredMissing),
    /// [`BindingChanged`](Self::BindingChanged) and
    /// [`ValueInvalid`](Self::ValueInvalid) are warnings about the result;
    /// every other kind means something is gone.
    #[must_use]
    pub fn discards_data(self) -> bool {
        !matches!(
            self,
            Self::RequiredMissing | Self::BindingChanged | Self::ValueInvalid
        )
    }
}

impl ::std::fmt::Display for LossKind {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        let s = match self {
            Self::ElementRemoved => "element not in target",
            Self::ResourceRemoved => "resource type not in target",
            Self::NotAResource => "not a resource",
            Self::ChoiceVariantUnsupported => "choice variant not in target",
            Self::CardinalityNarrowed => "does not repeat in target",
            Self::TypeChanged => "incompatible type in target",
            Self::RequiredMissing => "required by target but absent",
            Self::BindingChanged => "different required binding in target",
            Self::ValueInvalid => "not a legal value in target",
        };
        f.write_str(s)
    }
}

/// One thing the conversion changed or discarded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Loss {
    /// Where it happened, as a JSON-ish path into the source document, e.g.
    /// `"Observation.component[1].valueAttachment"`.
    pub path: String,
    /// What happened.
    pub kind: LossKind,
    /// The specifics — the offending type name, the two value-set URLs, the
    /// number of entries dropped.
    pub detail: String,
}

impl ::std::fmt::Display for Loss {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        write!(f, "{}: {} ({})", self.path, self.kind, self.detail)
    }
}

/// Everything the conversion changed or discarded, in document order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LossReport {
    losses: Vec<Loss>,
}

impl LossReport {
    /// Whether the conversion carried the whole document across untouched.
    #[must_use]
    pub fn is_lossless(&self) -> bool {
        self.losses.is_empty()
    }

    /// Whether any loss actually discarded data, as opposed to warning about
    /// data that was kept (see [`LossKind::discards_data`]).
    #[must_use]
    pub fn discarded_data(&self) -> bool {
        self.losses.iter().any(|l| l.kind.discards_data())
    }

    /// How many losses were recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.losses.len()
    }

    /// Whether no losses were recorded; the same question as
    /// [`is_lossless`](Self::is_lossless).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.losses.is_empty()
    }

    /// The losses, in document order.
    pub fn iter(&self) -> impl Iterator<Item = &Loss> {
        self.losses.iter()
    }

    /// Only the losses of a given kind.
    pub fn of_kind(&self, kind: LossKind) -> impl Iterator<Item = &Loss> {
        self.losses.iter().filter(move |l| l.kind == kind)
    }
}

impl<'a> IntoIterator for &'a LossReport {
    type Item = &'a Loss;
    type IntoIter = ::std::slice::Iter<'a, Loss>;

    fn into_iter(self) -> Self::IntoIter {
        self.losses.iter()
    }
}

impl ::std::fmt::Display for LossReport {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        if self.losses.is_empty() {
            return f.write_str("lossless");
        }
        for (i, loss) in self.losses.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{loss}")?;
        }
        Ok(())
    }
}

/// The result of a conversion: what the target release will accept, and what
/// that cost.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Converted {
    /// The converted document, ready to deserialize into the target release's
    /// model. [`Value::Null`] if the resource type does not exist in the target.
    pub value: Value,
    /// What was changed or discarded getting there.
    pub report: LossReport,
}

impl Converted {
    /// The converted document, or the report if anything was changed at all.
    ///
    /// For callers who would rather refuse a document than transmit a lossy
    /// version of it — a reasonable default when the receiver is a clinical
    /// system and a dropped element is a dropped fact.
    ///
    /// The bar is [`LossReport::is_lossless`], not
    /// [`LossReport::discarded_data`]: a `RequiredMissing` or a `ValueInvalid`
    /// means the result will not validate in the target, and a `BindingChanged`
    /// means a code that was legal may not be, so none is something a strict
    /// caller should be handed silently. Warnings alone are the exception —
    /// across the committed corpora, 2 to 5 documents of about 50 per release
    /// pair, against roughly half that convert cleanly — so this does not reject
    /// everything.
    ///
    /// # Errors
    ///
    /// The [`LossReport`], whenever the conversion was not lossless.
    pub fn strict(self) -> Result<Value, LossReport> {
        if self.report.is_lossless() {
            Ok(self.value)
        } else {
            Err(self.report)
        }
    }
}

/// Convert one resource's JSON from the `source` release to the `target`
/// release, driven by the two element tables.
///
/// Pass each release's `meta::elements()`. The `fhir` crate's
/// `convert::between` wraps this so the tables come from the release marker
/// types rather than by hand.
///
/// The returned [`Converted::value`] contains only what the target's model
/// accepts, so deserializing it into the target's `Resource` succeeds where
/// deserializing the source's JSON directly would have failed or silently
/// dropped fields.
///
/// The tables do not say which codes a value set holds, so this function
/// cannot tell that a code is missing from the target's list. Use
/// [`resource_with_codes`], or [`between`], which does that.
#[must_use]
pub fn resource(
    source: &'static [ElementMeta],
    target: &'static [ElementMeta],
    value: &Value,
) -> Converted {
    resource_with_codes(source, target, |_| None, value)
}

/// The codes the target release accepts for a value set, as
/// [`Release::required_codes`] gives them.
pub type RequiredCodes = fn(&str) -> Option<&'static [&'static str]>;

/// As [`resource`], also reporting [`LossKind::BindingChanged`] for a `code`
/// that `target_codes` does not list for the target's `required` value set.
#[must_use]
pub fn resource_with_codes(
    source: &'static [ElementMeta],
    target: &'static [ElementMeta],
    target_codes: RequiredCodes,
    value: &Value,
) -> Converted {
    let mut losses = Vec::new();
    let mut ctx = Ctx {
        source,
        target,
        target_codes,
        losses: &mut losses,
    };
    let converted = convert_resource(&mut ctx, value, "");
    Converted {
        value: converted.unwrap_or(Value::Null),
        report: LossReport { losses },
    }
}

/// Whether `name` is a concrete resource type: only resources have
/// `implicitRules`, which the abstract bases also declare.
fn is_resource_type(table: &'static [ElementMeta], name: &str) -> bool {
    const ABSTRACT: [&str; 4] = [
        "Resource",
        "DomainResource",
        "CanonicalResource",
        "MetadataResource",
    ];
    !name.contains('.')
        && !ABSTRACT.contains(&name)
        && meta::find(table, &format!("{name}.implicitRules")).is_some()
}

/// Convert a resource object, using its own `resourceType` as the context.
///
/// `Returns` `None` when the target release has no such resource type, which is
/// how a dropped `contained` entry and a dropped root resource share a path.
fn convert_resource(ctx: &mut Ctx, value: &Value, path: &str) -> Option<Value> {
    // A document with no `resourceType` cannot be converted, and must not fail
    // quietly: an empty report beside a null result would read as "nothing to
    // do" when the truth is "nothing was done".
    let type_name = value
        .as_object()
        .and_then(|o| o.get("resourceType"))
        .and_then(Value::as_str);
    let Some(type_name) = type_name else {
        ctx.losses.push(Loss {
            path: if path.is_empty() {
                "(root)".to_string()
            } else {
                path.to_string()
            },
            kind: LossKind::NotAResource,
            detail: "no resourceType; serialize the release's Resource enum, \
                     which carries the tag, rather than the resource struct"
                .to_string(),
        });
        return None;
    };
    let obj = value.as_object()?;
    let here = if path.is_empty() {
        type_name.to_string()
    } else {
        path.to_string()
    };

    if !is_resource_type(ctx.target, type_name) {
        // Known to the source as something else (a datatype, a backbone, an
        // abstract base) is a different fault from a resource the target lacks.
        let (kind, detail) = if meta::has_children(ctx.source, type_name)
            && !is_resource_type(ctx.source, type_name)
        {
            (
                LossKind::NotAResource,
                format!("{type_name} is not a resource type"),
            )
        } else {
            (
                LossKind::ResourceRemoved,
                format!("no {type_name} in the target release"),
            )
        };
        ctx.losses.push(Loss {
            path: here,
            kind,
            detail,
        });
        return None;
    }

    Some(Value::Object(ctx.object(obj, type_name, type_name, &here)))
}

/// The walk's fixed state: the two tables, the target's code lists and the
/// accumulating report.
struct Ctx<'a> {
    source: &'static [ElementMeta],
    target: &'static [ElementMeta],
    target_codes: RequiredCodes,
    losses: &'a mut Vec<Loss>,
}

impl Ctx<'_> {
    /// Convert every member of one object, in document order.
    ///
    /// `src_context` and `tgt_context` are the FHIR paths (or datatype names)
    /// this object sits at in each release; they differ whenever an element's
    /// type was renamed between the two.
    fn object(
        &mut self,
        obj: &Map<String, Value>,
        src_context: &str,
        tgt_context: &str,
        path: &str,
    ) -> Map<String, Value> {
        // A recursive backbone re-enters an ancestor rather than nesting for
        // ever, so `QuestionnaireResponse.item.answer.item` has no children of
        // its own and must be read as `QuestionnaireResponse.item`.
        let src_context = meta::resolve_content_reference(self.source, src_context);
        let tgt_context = meta::resolve_content_reference(self.target, tgt_context);
        let mut out = Map::new();

        for (key, value) in obj {
            // The resource's own tag. Elsewhere `resourceType` is an element
            // like any other (`ExampleScenario.instance.resourceType`).
            if key == "resourceType"
                && meta::find(self.source, &format!("{src_context}.resourceType")).is_none()
            {
                out.insert(key.clone(), value.clone());
                continue;
            }
            // `_field` carries the primitive extensions of `field`; it stands or
            // falls with the element it annotates.
            let sibling = key.starts_with('_');
            let base = key.strip_prefix('_').unwrap_or(key);
            let here = format!("{path}.{key}");

            let src_meta = meta::resolve(
                self.source,
                &format!("{src_context}.{base}"),
                src_context,
                base,
            );
            let Some(tgt_meta) = meta::resolve(
                self.target,
                &format!("{tgt_context}.{base}"),
                tgt_context,
                base,
            ) else {
                // Report a dropped `_field` only when its element is not present
                // to be reported in its own right, so one removal is one loss.
                if !sibling || !obj.contains_key(base) {
                    self.losses.push(Loss {
                        path: here,
                        kind: LossKind::ElementRemoved,
                        detail: format!("{tgt_context} has no {base}"),
                    });
                }
                continue;
            };

            let src_type = src_meta.and_then(|m| m.chosen_type(base));
            let tgt_type = tgt_meta.chosen_type(base);

            // A choice whose variant the target does not offer.
            if tgt_meta.is_choice() && tgt_type.is_none() {
                if !sibling || !obj.contains_key(base) {
                    let allowed = tgt_meta.type_codes().collect::<Vec<_>>().join(", ");
                    self.losses.push(Loss {
                        path: here,
                        kind: LossKind::ChoiceVariantUnsupported,
                        detail: format!("{} allows only: {allowed}", tgt_meta.path),
                    });
                }
                continue;
            }

            // A primitive that became a number, or a complex type that replaced
            // a primitive: the value cannot cross as it stands. If the target
            // is no longer a primitive, drop any `_field` sibling too so an
            // orphaned primitive extension is not emitted on a complex element.
            let src_kind = src_meta.and_then(|m| m.json_kind(base));
            let tgt_kind = tgt_meta.json_kind(base);
            if src_kind.is_some() && tgt_kind.is_some() && src_kind != tgt_kind {
                // An element with no type code reuses a backbone.
                let s = src_type.unwrap_or("BackboneElement");
                let t = tgt_type.unwrap_or("BackboneElement");
                if !sibling || !obj.contains_key(base) {
                    self.losses.push(Loss {
                        path: here,
                        kind: LossKind::TypeChanged,
                        detail: format!("{s} in the source, {t} in the target"),
                    });
                }
                continue;
            }

            let binding_reported = !sibling && self.check_binding(src_meta, tgt_meta, &here);

            // A `_field` sibling holds an `Element` (id and extensions),
            // whatever the element it annotates is typed as.
            let (child_src, child_tgt) = if sibling {
                ("Element", "Element")
            } else {
                (
                    src_meta.map_or(src_context, |m| child_context(m, src_type)),
                    child_context(tgt_meta, tgt_type),
                )
            };
            let converted = match self.fit_cardinality(value, tgt_meta, &here) {
                Fitted::AsIs(v) => self.value(v, child_src, child_tgt, tgt_type, &here),
                Fitted::Wrapped(v) => {
                    let at = format!("{here}[0]");
                    self.value(v, child_src, child_tgt, tgt_type, &at)
                        .map(|c| Value::Array(vec![c]))
                }
                Fitted::Drop => None,
            };
            if let Some(converted) = converted {
                if !sibling {
                    self.check_value(src_type, tgt_type, &converted, &here);
                    if !binding_reported {
                        self.check_code(tgt_meta, tgt_type, &converted, &here);
                    }
                }
                out.insert(key.clone(), converted);
            }
        }

        self.check_required(&out, tgt_context, path);
        out
    }

    /// A removed resource is absent. A JSON null can be a positional
    /// placeholder in a repeating primitive and must survive conversion.
    fn value(
        &mut self,
        value: &Value,
        src_context: &str,
        tgt_context: &str,
        type_code: Option<&str>,
        path: &str,
    ) -> Option<Value> {
        match value {
            Value::Array(items) => {
                let kept: Vec<_> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, item)| {
                        let at = format!("{path}[{i}]");
                        self.value(item, src_context, tgt_context, type_code, &at)
                    })
                    .collect();
                (items.is_empty() || !kept.is_empty()).then_some(Value::Array(kept))
            }
            Value::Object(obj) => {
                // `contained`, and `Bundle.entry.resource`, hold whole resources
                // whose context is their own `resourceType`, not this path.
                // The type says so, not the keys: `resourceType` is also the name
                // of ordinary elements (`ExampleScenario.instance.resourceType`).
                if type_code == Some("Resource") {
                    return convert_resource(self, value, path);
                }
                Some(Value::Object(self.object(
                    obj,
                    src_context,
                    tgt_context,
                    path,
                )))
            }
            other => Some(other.clone()),
        }
    }

    /// Match the value's JSON shape to the target's cardinality without
    /// cloning intermediate subtrees.
    ///
    /// FHIR JSON writes a repeating element as an array and a singular one as a
    /// bare value, so an element that repeats in only one of the two releases
    /// has to be wrapped or unwrapped. Wrapping loses nothing and is silent;
    /// unwrapping past the first entry does, and is reported.
    fn fit_cardinality<'v>(
        &mut self,
        value: &'v Value,
        tgt_meta: &'static ElementMeta,
        path: &str,
    ) -> Fitted<'v> {
        let Some(items) = value.as_array() else {
            // Singular in the source, repeating in the target: wrap it. `null`
            // is left alone — it is a placeholder in a `_field` array, not a
            // value to promote.
            if tgt_meta.is_multiple() && !value.is_null() {
                return Fitted::Wrapped(value);
            }
            return Fitted::AsIs(value);
        };
        if tgt_meta.is_multiple() {
            return Fitted::AsIs(value);
        }
        match items.len() {
            0 => {
                // An empty array cannot be unwrapped into a singular element;
                // drop it rather than emitting invalid `"field": []` JSON.
                self.losses.push(Loss {
                    path: path.to_string(),
                    kind: LossKind::CardinalityNarrowed,
                    detail: format!(
                        "0 entries, but {} is {}..{}",
                        tgt_meta.path, tgt_meta.min, tgt_meta.max
                    ),
                });
                Fitted::Drop
            }
            // A one-entry array for a singular target still has to be unwrapped,
            // but nothing is lost by doing it.
            1 => Fitted::AsIs(&items[0]),
            n => {
                self.losses.push(Loss {
                    path: path.to_string(),
                    kind: LossKind::CardinalityNarrowed,
                    detail: format!(
                        "{n} entries, but {} is {}..{}",
                        tgt_meta.path, tgt_meta.min, tgt_meta.max
                    ),
                });
                Fitted::AsIs(&items[0])
            }
        }
    }

    /// Warn when the target binds the element to a different value set with
    /// `required` strength, so a code that was legal may no longer be. Returns
    /// whether it did.
    fn check_binding(
        &mut self,
        src_meta: Option<&'static ElementMeta>,
        tgt_meta: &'static ElementMeta,
        path: &str,
    ) -> bool {
        let Some(tgt) = tgt_meta.binding else {
            return false;
        };
        if tgt.strength != meta::BindingStrength::Required {
            return false;
        }
        let src = src_meta.and_then(|m| m.binding);
        let same = src.is_some_and(|s| {
            s.strength == meta::BindingStrength::Required
                && canonical_vs(s.value_set) == canonical_vs(tgt.value_set)
        });
        if same {
            return false;
        }
        self.losses.push(Loss {
            path: path.to_string(),
            kind: LossKind::BindingChanged,
            detail: match src.and_then(|s| s.value_set) {
                Some(from) => format!("{from} → {}", tgt.value_set.unwrap_or("(none)")),
                None => format!("now required: {}", tgt.value_set.unwrap_or("(none)")),
            },
        });
        true
    }

    /// Warn when a value that was legal under the source's primitive type is
    /// not under the target's. Neither the value nor its text is quoted.
    fn check_value(
        &mut self,
        src_type: Option<&str>,
        tgt_type: Option<&str>,
        value: &Value,
        path: &str,
    ) {
        let (Some(from), Some(to)) = (src_type, tgt_type) else {
            return;
        };
        if from == to {
            return;
        }
        let illegal = |v: &Value| !v.is_null() && !is_legal(to, v);
        let found = match value {
            Value::Array(items) => items.iter().any(illegal),
            one => illegal(one),
        };
        if found {
            self.losses.push(Loss {
                path: path.to_string(),
                kind: LossKind::ValueInvalid,
                detail: format!("{from} in the source, {to} in the target"),
            });
        }
    }

    /// Warn when a `code` is not one the target's `required` value set lists.
    /// The same value set holds different codes in different releases. The
    /// code is not quoted: it is data from the document.
    fn check_code(
        &mut self,
        tgt_meta: &'static ElementMeta,
        tgt_type: Option<&str>,
        value: &Value,
        path: &str,
    ) {
        let Some(binding) = tgt_meta.binding else {
            return;
        };
        if binding.strength != meta::BindingStrength::Required || tgt_type != Some("code") {
            return;
        }
        let Some(value_set) = binding.value_set else {
            return;
        };
        let Some(codes) = (self.target_codes)(value_set) else {
            return;
        };
        let outside = |v: &Value| v.as_str().is_some_and(|code| !codes.contains(&code));
        let found = match value {
            Value::Array(items) => items.iter().any(outside),
            one => outside(one),
        };
        if found {
            self.losses.push(Loss {
                path: path.to_string(),
                kind: LossKind::BindingChanged,
                detail: format!("the code is not in {value_set}"),
            });
        }
    }

    /// Report the target's mandatory elements that the converted object lacks.
    ///
    /// This does not repair anything — there is nothing honest to put in a
    /// missing required field — but it is the difference between a document that
    /// will fail validation and one you know will.
    fn check_required(&mut self, out: &Map<String, Value>, tgt_context: &str, path: &str) {
        let prefix = format!("{tgt_context}.");
        for el in meta::elements_with_prefix(self.target, &prefix) {
            let Some(name) = el.path.strip_prefix(&prefix) else {
                continue;
            };
            // Direct children only; grandchildren are checked when built.
            if !el.is_required() || name.contains('.') {
                continue;
            }
            let present = if el.is_choice() {
                let base = name.trim_end_matches("[x]");
                out.keys()
                    .any(|k| meta::choice_suffix(el, k).is_some() && k.starts_with(base))
            } else {
                out.contains_key(name)
            };
            if !present {
                self.losses.push(Loss {
                    path: format!("{path}.{name}"),
                    kind: LossKind::RequiredMissing,
                    detail: format!("{} is {}..{}", el.path, el.min, el.max),
                });
            }
        }
    }
}

/// Whether `value` is lexically legal for the primitive type `code`. Types with
/// no rule narrower than their JSON kind accept everything.
fn is_legal(code: &str, value: &Value) -> bool {
    let text = value.as_str();
    match code {
        "id" => text.is_some_and(validate::is_valid_id),
        "code" => text.is_some_and(validate::is_valid_code),
        "uri" | "url" | "canonical" => text.is_some_and(validate::is_valid_uri_like),
        "oid" => text.is_some_and(|s| s.starts_with("urn:oid:")),
        "uuid" => text.is_some_and(|s| s.starts_with("urn:uuid:")),
        "integer64" => text.is_some_and(|s| s.parse::<i64>().is_ok()),
        "positiveInt" => value
            .as_u64()
            .is_some_and(|n| n > 0 && n <= u64::from(u32::MAX)),
        "unsignedInt" => value.as_u64().is_some_and(|n| n <= u64::from(u32::MAX)),
        "date" => text.is_some_and(|s| DateParts::parse(s).is_some()),
        // A moment: a full date, a time and a time zone.
        "instant" => text.is_some_and(|s| {
            s.split_once('T').is_some_and(|(date, time)| {
                DateParts::parse(date).is_some_and(|d| d.day.is_some())
                    && time.contains(['Z', '+', '-'])
            })
        }),
        _ => true,
    }
}

/// Borrowed result of cardinality adaptation, avoiding intermediate subtree clones.
enum Fitted<'a> {
    AsIs(&'a Value),
    Wrapped(&'a Value),
    Drop,
}

/// The context a child of this element sits in: a named datatype switches to
/// that type, a backbone keeps the element's own path.
/// A `contentReference` element (a recursive backbone) declares no type at all;
/// its own path is the right answer there too, because [`meta::resolve_content_reference`]
/// maps that path back to the one it re-enters.
fn child_context(el: &'static ElementMeta, type_code: Option<&'static str>) -> &'static str {
    match type_code {
        Some(code) if meta::is_datatype(code) => code,
        _ => el.path,
    }
}

/// A value-set URL without its `|version` suffix, so R4's
/// `…/observation-status` and R5's `…/observation-status|5.0.0` compare equal.
fn canonical_vs(url: Option<&'static str>) -> Option<&'static str> {
    url.map(|u| u.split('|').next().unwrap_or(u))
}

/// Convert a resource's JSON from release `S` to release `T`.
///
/// Name the releases by their marker types — `r5::R5` and
/// friends — and the element tables come from them:
///
/// ```
/// use fhir::convert;
/// use fhir::r5::R5;
///
/// let obs = serde_json::json!({
///     "resourceType": "Observation",
///     "status": "final",
///     "code": { "text": "body weight" },
/// });
///
/// let out = convert::between::<R5, R5>(&obs);
/// assert!(out.report.is_lossless(), "{}", out.report);
/// ```
///
/// The returned [`Converted::value`] holds only what `T` accepts, so
/// deserializing it into `T`'s model succeeds where feeding it the source's
/// JSON directly would have failed — or, worse, quietly succeeded with fields
/// missing.
#[must_use]
pub fn between<S: Release, T: Release>(value: &Value) -> Converted {
    resource_with_codes(S::elements(), T::elements(), T::required_codes, value)
}

/// Convert from release `S` to release `T`, or refuse.
///
/// [`between`] always produces a document and tells you what it cost. This
/// produces one only when it cost nothing, which is the right shape for callers
/// who would rather reject a document than forward a lossy version of it — in a
/// clinical exchange, a dropped element is a dropped fact, and the receiver has
/// no way to know it was ever there.
///
/// ```
/// use fhir::convert;
/// use fhir::r5::R5;
///
/// let obs = serde_json::json!({
///     "resourceType": "Observation",
///     "status": "final",
///     "code": { "text": "body weight" },
/// });
///
/// let value = convert::strict::<R5, R5>(&obs).expect("a release can represent its own documents");
/// assert_eq!(value["status"], "final");
/// ```
///
/// The error carries the whole [`LossReport`], so a caller that rejects a
/// document can still say precisely why:
///
/// ```
/// # use fhir::convert;
/// # use fhir::r5::R5;
/// let not_a_resource = serde_json::json!({ "status": "final" });
///
/// match convert::strict::<R5, R5>(&not_a_resource) {
///     Ok(_) => panic!("it has no resourceType"),
///     Err(report) => assert!(!report.is_lossless()),
/// }
/// ```
///
/// # Errors
///
/// The [`LossReport`], whenever the conversion was not lossless. See
/// [`Converted::strict`] for why warnings count as well as discarded data.
pub fn strict<S: Release, T: Release>(value: &Value) -> Result<Value, LossReport> {
    between::<S, T>(value).strict()
}

/// Convert a typed resource from release `S` into release `T`'s JSON.
///
/// The same conversion as [`between`], starting from a value of the source
/// release's model rather than from JSON you already have.
///
/// It takes the release's [`Resource`](crate::release::Release::Resource)
/// enum rather than a bare resource struct, and must: `resourceType` comes from
/// that enum's serde tag, so a `Patient` on its own does not say it is a
/// `Patient` and there would be nothing for the converter to key on.
///
/// ```
/// use fhir::convert;
/// use fhir::r5::{R5, resources::{Patient, Resource}, types};
///
/// let patient = Resource::Patient(Box::new(Patient {
///     id: Some(types::String("example".to_string())),
///     ..Default::default()
/// }));
///
/// let out = convert::from_typed::<R5, R5>(&patient);
/// assert_eq!(out.value["id"], "example");
/// assert!(out.report.is_lossless(), "{}", out.report);
/// ```
#[must_use]
pub fn from_typed<S: Release, T: Release>(resource: &S::Resource) -> Converted {
    let value = serde_json::to_value(resource).unwrap_or(Value::Null);
    between::<S, T>(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The engine is release-agnostic, so its unit tests build small tables by
    // hand rather than depending on a release crate — `fhir-core` cannot see
    // one. The conversions against the real R3/R4/R5 tables live in the `fhir`
    // crate's tests, where the models are in scope.

    const EMPTY: &[&str] = &[];

    macro_rules! el {
        ($path:expr, $min:expr, $max:expr, $ty:expr) => {
            ElementMeta {
                path: $path,
                min: $min,
                max: $max,
                is_summary: false,
                binding: None,
                types: &[TypeRef {
                    code: $ty,
                    target_profiles: EMPTY,
                }],
                content_reference: None,
            }
        };
    }

    use crate::meta::TypeRef;

    static SRC: &[ElementMeta] = &[
        el!("Thing.gone", 0, "1", "string"),
        el!("Thing.implicitRules", 0, "1", "uri"),
        el!("Thing.kept", 0, "1", "string"),
        el!("Thing.many", 0, "*", "string"),
        el!("Thing.num", 0, "1", "string"),
    ];

    // Sorted by path, as the generated tables are: `meta::find` binary-searches.
    static TGT: &[ElementMeta] = &[
        el!("Thing.implicitRules", 0, "1", "uri"),
        el!("Thing.kept", 0, "1", "string"),
        el!("Thing.many", 0, "1", "string"),
        el!("Thing.needed", 1, "1", "string"),
        el!("Thing.num", 0, "1", "integer"),
    ];

    #[test]
    fn the_fixtures_are_sorted() {
        for table in [SRC, TGT] {
            assert!(
                table.windows(2).all(|w| w[0].path < w[1].path),
                "an unsorted table silently breaks the binary search in meta::find"
            );
        }
    }

    fn convert(json: &str) -> Converted {
        resource(SRC, TGT, &::serde_json::from_str(json).unwrap())
    }

    #[test]
    fn drops_an_element_the_target_lacks() {
        let out = convert(r#"{"resourceType":"Thing","gone":"x","kept":"y"}"#);
        assert_eq!(out.value["kept"], "y");
        assert!(out.value.get("gone").is_none());
        let loss = out.report.of_kind(LossKind::ElementRemoved).next().unwrap();
        assert_eq!(loss.path, "Thing.gone");
    }

    #[test]
    fn narrows_a_repeating_element_and_says_how_much() {
        let out = convert(r#"{"resourceType":"Thing","many":["a","b","c"]}"#);
        assert_eq!(out.value["many"], "a");
        let loss = out
            .report
            .of_kind(LossKind::CardinalityNarrowed)
            .next()
            .unwrap();
        assert!(loss.detail.contains("3 entries"));
    }

    #[test]
    fn drops_a_value_whose_json_kind_changed() {
        let out = convert(r#"{"resourceType":"Thing","num":"12"}"#);
        assert!(out.value.get("num").is_none());
        assert_eq!(
            out.report.of_kind(LossKind::TypeChanged).count(),
            1,
            "a string cannot be carried into an integer element"
        );
    }

    #[test]
    fn reports_a_required_element_it_cannot_invent() {
        let out = convert(r#"{"resourceType":"Thing","kept":"y"}"#);
        let loss = out
            .report
            .of_kind(LossKind::RequiredMissing)
            .next()
            .unwrap();
        assert_eq!(loss.path, "Thing.needed");
        assert!(
            !loss.kind.discards_data(),
            "nothing was dropped; the result merely will not validate"
        );
    }

    #[test]
    fn a_document_with_no_resource_type_is_reported_not_silently_nulled() {
        // Serializing a bare resource struct lands here, because `resourceType`
        // comes from the release's `Resource` enum tag. Returning null with an
        // empty report would be a silent failure.
        let out = resource(SRC, TGT, &::serde_json::json!({"kept": "y"}));
        assert_eq!(out.value, Value::Null);
        assert!(
            !out.report.is_lossless(),
            "a null result needs an explanation"
        );
        assert_eq!(out.report.of_kind(LossKind::NotAResource).count(), 1);
    }

    #[test]
    fn an_unknown_resource_type_yields_null_not_an_empty_object() {
        let out = resource(SRC, TGT, &::serde_json::json!({"resourceType": "Other"}));
        assert_eq!(out.value, Value::Null);
        assert_eq!(out.report.of_kind(LossKind::ResourceRemoved).count(), 1);
    }

    #[test]
    fn a_lossless_conversion_says_so() {
        let out = convert(r#"{"resourceType":"Thing","kept":"y","needed":"z"}"#);
        assert!(out.report.is_lossless(), "{}", out.report);
        assert!(!out.report.discarded_data());
    }

    #[test]
    fn strict_passes_a_clean_conversion_through() {
        let out = convert(r#"{"resourceType":"Thing","kept":"y","needed":"z"}"#);
        let value = out.strict().expect("nothing was lost");
        assert_eq!(value["kept"], "y");
    }

    #[test]
    fn strict_refuses_a_lossy_one_and_hands_back_the_reason() {
        let out = convert(r#"{"resourceType":"Thing","gone":"x","needed":"z"}"#);
        let report = out.strict().expect_err("an element was dropped");
        assert_eq!(report.of_kind(LossKind::ElementRemoved).count(), 1);
    }

    #[test]
    fn strict_refuses_a_warning_too_even_though_nothing_was_dropped() {
        // `needed` is absent, so nothing was discarded — but the result will
        // not validate in the target, which a strict caller must not be handed
        // without being told.
        let out = convert(r#"{"resourceType":"Thing","kept":"y"}"#);
        assert!(!out.report.discarded_data(), "nothing was dropped");
        assert!(out.strict().is_err(), "and yet it must not pass strict");
    }

    #[test]
    fn a_primitive_extension_sibling_follows_its_element() {
        // `_gone` annotates an element the target does not have, so it goes too
        // — and the pair is reported once, not twice.
        let out = convert(r#"{"resourceType":"Thing","gone":"x","_gone":{"id":"a"}}"#);
        assert!(out.value.get("_gone").is_none());
        assert_eq!(out.report.of_kind(LossKind::ElementRemoved).count(), 1);
    }

    #[test]
    fn type_change_drops_primitive_extension_sibling() {
        let out = convert(r#"{"resourceType":"Thing","num":"12","_num":{"id":"a"}}"#);
        assert!(out.value.get("num").is_none());
        assert!(out.value.get("_num").is_none());
        assert_eq!(out.report.of_kind(LossKind::TypeChanged).count(), 1);
    }

    #[test]
    fn empty_array_on_singular_target_is_dropped() {
        let out = convert(r#"{"resourceType":"Thing","many":[],"needed":"z"}"#);
        assert!(out.value.get("many").is_none());
        assert_eq!(out.report.of_kind(LossKind::CardinalityNarrowed).count(), 1);
    }

    #[test]
    fn full_convert_branches_choices_bindings_nesting_and_display() {
        use crate::meta::{BindingMeta, BindingStrength};

        static RICH_SRC: &[ElementMeta] = &[
            ElementMeta {
                path: "Box.code",
                min: 0,
                max: "1",
                is_summary: false,
                binding: Some(BindingMeta {
                    strength: BindingStrength::Required,
                    value_set: Some("http://hl7.org/fhir/vs/old|4.0.1"),
                }),
                types: &[TypeRef {
                    code: "code",
                    target_profiles: EMPTY,
                }],
                content_reference: None,
            },
            el!("Box.contained", 0, "*", "Resource"),
            el!("Box.detail", 0, "1", "HumanName"),
            el!("Box.implicitRules", 0, "1", "uri"),
            el!("Box.one", 0, "1", "string"),
            el!("Box.single", 0, "*", "string"),
            ElementMeta {
                path: "Box.val[x]",
                min: 0,
                max: "1",
                is_summary: false,
                binding: None,
                types: &[
                    TypeRef {
                        code: "string",
                        target_profiles: EMPTY,
                    },
                    TypeRef {
                        code: "integer",
                        target_profiles: EMPTY,
                    },
                ],
                content_reference: None,
            },
            el!("HumanName.family", 0, "1", "string"),
            el!("Sub.implicitRules", 0, "1", "uri"),
            el!("Sub.x", 0, "1", "string"),
        ];

        static RICH_TGT: &[ElementMeta] = &[
            ElementMeta {
                path: "Box.code",
                min: 0,
                max: "1",
                is_summary: false,
                binding: Some(BindingMeta {
                    strength: BindingStrength::Required,
                    value_set: Some("http://hl7.org/fhir/vs/new|5.0.0"),
                }),
                types: &[TypeRef {
                    code: "code",
                    target_profiles: EMPTY,
                }],
                content_reference: None,
            },
            el!("Box.contained", 0, "*", "Resource"),
            el!("Box.detail", 0, "1", "HumanName"),
            el!("Box.implicitRules", 0, "1", "uri"),
            el!("Box.one", 0, "*", "string"),
            el!("Box.single", 0, "1", "string"),
            ElementMeta {
                path: "Box.val[x]",
                min: 1,
                max: "1",
                is_summary: false,
                binding: None,
                types: &[TypeRef {
                    code: "string",
                    target_profiles: EMPTY,
                }],
                content_reference: None,
            },
            el!("HumanName.family", 0, "1", "string"),
        ];

        let doc = ::serde_json::json!({
            "resourceType": "Box",
            "code": "a",
            "one": "wrap-me",
            "single": ["unwrap-me"],
            "detail": {"family": "Ada"},
            "valInteger": 5,
            "_valInteger": {"id": "vi"},
            "contained": [
                {"resourceType": "Sub", "x": "gone"},
                {"missingType": true}
            ]
        });
        let out = resource(RICH_SRC, RICH_TGT, &doc);
        assert_eq!(out.value["one"], ::serde_json::json!(["wrap-me"]));
        assert_eq!(out.value["single"], "unwrap-me");
        assert_eq!(out.value["detail"]["family"], "Ada");
        assert!(out.value.get("valInteger").is_none());
        assert!(out.value.get("contained").is_none());
        assert_eq!(out.report.of_kind(LossKind::BindingChanged).count(), 1);
        assert_eq!(
            out.report
                .of_kind(LossKind::ChoiceVariantUnsupported)
                .count(),
            1
        );
        assert_eq!(out.report.of_kind(LossKind::ResourceRemoved).count(), 1);
        assert_eq!(out.report.of_kind(LossKind::NotAResource).count(), 1);
        assert_eq!(out.report.of_kind(LossKind::RequiredMissing).count(), 1);
        assert!(out.report.len() >= 5);
        assert!(!out.report.is_empty());
        assert_eq!(out.report.iter().count(), out.report.len());
        assert_eq!((&out.report).into_iter().count(), out.report.len());
        assert!(out.report.discarded_data());
        let rendered = out.report.to_string();
        assert!(rendered.contains("different required binding in target"));
        assert!(rendered.contains("choice variant not in target"));
        assert!(rendered.contains("resource type not in target"));
        assert!(rendered.contains("not a resource"));
        assert!(rendered.contains("required by target but absent"));

        // Same required binding across releases is silent; example binding is silent;
        // newly required is reported. (Tables must be sorted by path for binary search!)
        let binding_added = resource(
            &[
                el!("B.c", 0, "1", "code"),
                el!("B.ex", 0, "1", "code"),
                el!("B.implicitRules", 0, "1", "uri"),
                ElementMeta {
                    path: "B.same",
                    min: 0,
                    max: "1",
                    is_summary: false,
                    binding: Some(BindingMeta {
                        strength: BindingStrength::Required,
                        value_set: Some("http://hl7.org/fhir/vs/same|4.0.1"),
                    }),
                    types: &[TypeRef {
                        code: "code",
                        target_profiles: EMPTY,
                    }],
                    content_reference: None,
                },
            ],
            &[
                ElementMeta {
                    path: "B.c",
                    min: 0,
                    max: "1",
                    is_summary: false,
                    binding: Some(BindingMeta {
                        strength: BindingStrength::Required,
                        value_set: Some("http://hl7.org/fhir/vs/x"),
                    }),
                    types: &[TypeRef {
                        code: "code",
                        target_profiles: EMPTY,
                    }],
                    content_reference: None,
                },
                ElementMeta {
                    path: "B.ex",
                    min: 0,
                    max: "1",
                    is_summary: false,
                    binding: Some(BindingMeta {
                        strength: BindingStrength::Example,
                        value_set: Some("http://hl7.org/fhir/vs/ex"),
                    }),
                    types: &[TypeRef {
                        code: "code",
                        target_profiles: EMPTY,
                    }],
                    content_reference: None,
                },
                el!("B.implicitRules", 0, "1", "uri"),
                ElementMeta {
                    path: "B.same",
                    min: 0,
                    max: "1",
                    is_summary: false,
                    binding: Some(BindingMeta {
                        strength: BindingStrength::Required,
                        value_set: Some("http://hl7.org/fhir/vs/same|5.0.0"),
                    }),
                    types: &[TypeRef {
                        code: "code",
                        target_profiles: EMPTY,
                    }],
                    content_reference: None,
                },
            ],
            &::serde_json::json!({"resourceType": "B", "c": "x", "same": "ok", "_same": {"id": "s1"}, "ex": "ok"}),
        );
        assert_eq!(
            binding_added
                .report
                .of_kind(LossKind::BindingChanged)
                .count(),
            1
        );
        assert!(binding_added.report.to_string().contains("now required"));

        // Display for empty LossReport and remaining LossKind labels.
        let clean = convert(r#"{"resourceType":"Thing","kept":"y","needed":"z"}"#);
        assert_eq!(clean.report.to_string(), "lossless");
        assert_eq!(
            LossKind::ElementRemoved.to_string(),
            "element not in target"
        );
        assert_eq!(
            LossKind::CardinalityNarrowed.to_string(),
            "does not repeat in target"
        );
        assert_eq!(
            LossKind::TypeChanged.to_string(),
            "incompatible type in target"
        );
        assert!(LossKind::TypeChanged.discards_data());
        assert!(!LossKind::BindingChanged.discards_data());
    }

    #[test]
    fn a_code_the_target_does_not_list_is_reported() {
        use crate::meta::{BindingMeta, BindingStrength};

        static TABLE: &[ElementMeta] = &[
            ElementMeta {
                path: "B.c",
                min: 0,
                max: "*",
                is_summary: false,
                binding: Some(BindingMeta {
                    strength: BindingStrength::Required,
                    value_set: Some("urn:vs|1"),
                }),
                types: &[TypeRef {
                    code: "code",
                    target_profiles: EMPTY,
                }],
                content_reference: None,
            },
            el!("B.implicitRules", 0, "1", "uri"),
        ];
        fn codes(url: &str) -> Option<&'static [&'static str]> {
            (url == "urn:vs|1").then_some(&["yes"])
        }
        let run = |c: Value| {
            let doc = ::serde_json::json!({ "resourceType": "B", "c": c });
            resource_with_codes(TABLE, TABLE, codes, &doc)
        };
        assert!(run(::serde_json::json!(["yes", null])).report.is_lossless());
        let out = run(::serde_json::json!(["yes", "Secret"]));
        assert_eq!(out.value["c"][1], "Secret", "the value is kept");
        assert_eq!(out.report.of_kind(LossKind::BindingChanged).count(), 1);
        assert!(!out.report.to_string().contains("Secret"));
        // Without the lists there is nothing to compare with.
        let doc = ::serde_json::json!({ "resourceType": "B", "c": ["no"] });
        assert!(resource(TABLE, TABLE, &doc).report.is_lossless());
    }

    #[test]
    fn each_primitive_type_has_its_lexical_rule() {
        for (code, good, bad) in [
            ("id", "\"a-1\"", "\"a b\""),
            ("code", "\"a b\"", "\" a\""),
            ("uri", "\"urn:x\"", "\" urn:x\""),
            ("oid", "\"urn:oid:1.2\"", "\"1.2\""),
            ("uuid", "\"urn:uuid:0\"", "\"0\""),
            ("integer64", "\"-9\"", "\"nine\""),
            ("positiveInt", "1", "0"),
            ("unsignedInt", "0", "1.5"),
            ("date", "\"2020-01\"", "\"2020-01-01T00:00:00Z\""),
            ("instant", "\"2020-01-01T00:00:00+01:00\"", "\"2020-01-01\""),
        ] {
            let parse = |s: &str| ::serde_json::from_str::<Value>(s).unwrap();
            assert!(is_legal(code, &parse(good)), "{code} {good}");
            assert!(!is_legal(code, &parse(bad)), "{code} {bad}");
        }
        assert!(is_legal("string", &::serde_json::json!(" anything ")));
        assert!(
            LossKind::ValueInvalid
                .to_string()
                .contains("not a legal value")
        );
        assert!(!LossKind::ValueInvalid.discards_data());
    }
}
