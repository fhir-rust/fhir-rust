//! The generator: a seeded walk over a release's `meta` table.
//!
//! # How an instance is built
//!
//! 1. **Walk.** Starting at the resource's root path, every child element in
//!    the `meta` table is considered. Required ones are always written;
//!    optional ones with probability [`Options::fill`] while above
//!    [`Options::max_depth`]. A backbone element recurses into its own path
//!    (`Patient.contact.name`), a datatype into the datatype's elements
//!    (`HumanName.given`), a `contentReference` into its target
//!    (`Questionnaire.item.item` → `Questionnaire.item`), and a `value[x]`
//!    choice picks one of its types.
//! 2. **Shape.** A handful of datatypes are built directly rather than
//!    walked, because a random walk would violate one of the invariants the
//!    model enforces (spec `R10`): `Extension` (`ext-1`), the `Quantity`
//!    family (`qty-3`), `Attachment` (`att-1`), `Parameters.parameter`
//!    (`inv-1`) and `DataRequirement` filters (`drq-1`). A `Coding` or
//!    `CodeableConcept` with a `required` binding takes a code from its value
//!    set. `Reference` targets a
//!    type its element allows, `Narrative` carries real XHTML, and a `Period`
//!    ends after it starts. An object the walk left empty gets one child, so
//!    `ele-1` (a value or children) holds.
//! 3. **Mark.** The resource gets a fresh `id` and a `meta` carrying the HL7
//!    `HTEST` ("test health data") security label and a `synthetic-random`
//!    tag. Neither is optional.
//! 4. **Check.** The JSON is deserialized into the release's typed
//!    `Resource` and run through `Validate`. A draw that fails either is
//!    discarded and the walk repeated with the stream's next values, up to
//!    [`Options::max_attempts`].
//!
//! Only a draw that survives step 4 is ever returned.

use std::marker::PhantomData;

use fhir_core::meta::{self, BindingStrength, ElementMeta, TypeRef};
use serde_json::{Map, Value, json};

use crate::primitive::{self, Context, EXAMPLE_BASE};
use crate::rng::Rng;
use crate::{Error, FakeRelease, Options};

/// Elements never generated, at any depth.
///
/// `modifierExtension` and `implicitRules` change the meaning of everything
/// around them, which is the opposite of what test data should do;
/// `contained` resources bring their own invariants (`dom-2`, `dom-4`) for
/// little benefit.
const NEVER: &[&str] = &["modifierExtension", "implicitRules", "contained"];

/// Elements the walk leaves out of a resource's root, because step 3 writes
/// them.
const WRITTEN_AT_ROOT: &[&str] = &["id", "meta"];

/// The `Quantity` profiles, built as quantities so `qty-3` (a `code` needs a
/// `system`) always holds.
const QUANTITIES: &[&str] = &[
    "Quantity",
    "SimpleQuantity",
    "Age",
    "Count",
    "Distance",
    "Duration",
    "MoneyQuantity",
];

/// UCUM, the unit system every generated quantity is coded in.
const UCUM: &str = "http://unitsofmeasure.org";

/// The `meta.tag` system marking a resource as made by this crate. An
/// identifier, not a promise that the URL resolves.
pub const SYNTHETIC_TAG_SYSTEM: &str = "https://fhir-rust.github.io/fhir-fake/synthetic";

/// The `meta.tag` code marking a resource as made by this crate.
pub const SYNTHETIC_TAG_CODE: &str = "synthetic-random";

/// How deep the walk may go even for *required* elements before it gives up on
/// a draw. Required-only chains in FHIR are short; this only stops a
/// pathological cycle.
const HARD_DEPTH_MARGIN: usize = 8;

/// A seeded source of random, valid FHIR resources for release `R`.
///
/// `R` is a release marker such as [`R5`](crate::r5::R5) or `R4` (feature `r4`), each
/// behind the cargo feature of the same name.
///
/// ```
/// use fhir_fake::r5::R5;
/// use fhir_fake::r5::resources::Resource;
/// use fhir_fake::Generator;
///
/// let mut generator = Generator::<R5>::new(2026);
/// let patient = generator.resource("Patient")?;
/// assert!(matches!(patient, Resource::Patient(_)));
///
/// // Every resource is marked as test data, with the HL7 security label for it.
/// let json = serde_json::to_value(&patient).unwrap();
/// assert_eq!(json["meta"]["security"][0]["code"], "HTEST");
/// # Ok::<(), fhir_fake::Error>(())
/// ```
///
/// A generator is a stream: each call advances it, so the n-th value depends on
/// everything drawn before it. Two generators with the same seed and
/// [`Options`] produce the same sequence for the same calls.
#[derive(Debug, Clone)]
pub struct Generator<R: FakeRelease> {
    rng: Rng,
    options: Options,
    /// Content-reference targets and datatypes being expanded, innermost last;
    /// what stops a recursive structure from expanding for ever.
    stack: Vec<&'static str>,
    release: PhantomData<fn() -> R>,
}

/// What an element's chosen type resolves to.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// Children at this path: a backbone element or a content reference.
    Object(&'static str),
    /// A FHIR primitive, by type code.
    Primitive(&'static str),
    /// A complex datatype, by type code, with the type reference that named it.
    Datatype(&'static str, &'static TypeRef),
}

impl<R: FakeRelease> Generator<R> {
    /// A generator seeded with `seed`, using [`Options::default`].
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self::with_options(seed, Options::default())
    }

    /// A generator seeded with `seed`, using `options`.
    #[must_use]
    pub fn with_options(seed: u64, options: Options) -> Self {
        Self {
            rng: Rng::new(seed),
            options,
            stack: Vec::new(),
            release: PhantomData,
        }
    }

    /// The options this generator was made with.
    #[must_use]
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// A random, valid resource of type `resource_type` (e.g. `"Patient"`).
    ///
    /// # Errors
    ///
    /// [`Error::UnknownResourceType`] if the release has no such resource, and
    /// [`Error::Exhausted`] if no draw passed validation.
    pub fn resource(&mut self, resource_type: &str) -> Result<R::Resource, Error> {
        let name = Self::lookup(resource_type)?;
        let mut reason = String::new();
        for _ in 0..self.options.max_attempts {
            match self.draw(name).and_then(|json| Self::check(json)) {
                Ok(resource) => return Ok(resource),
                Err(why) => reason = why,
            }
        }
        Err(Error::Exhausted {
            resource_type: name.to_string(),
            attempts: self.options.max_attempts,
            reason,
        })
    }

    /// A random, valid resource of a uniformly chosen type.
    ///
    /// # Errors
    ///
    /// [`Error::Exhausted`] if no draw of the chosen type passed validation.
    pub fn any_resource(&mut self) -> Result<R::Resource, Error> {
        let name = self
            .rng
            .pick(R::resource_types())
            .copied()
            .unwrap_or("Patient");
        self.resource(name)
    }

    /// A random, valid resource of one of `resource_types`, chosen uniformly.
    /// An empty list means any type.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownResourceType`] if any listed name is unknown, whether
    /// or not it would have been the one chosen; otherwise as
    /// [`resource`](Self::resource).
    pub fn one_of(&mut self, resource_types: &[&str]) -> Result<R::Resource, Error> {
        for name in resource_types {
            Self::lookup(name)?;
        }
        match self.rng.pick(resource_types) {
            Some(name) => self.resource(name),
            None => self.any_resource(),
        }
    }

    /// A FHIR message: a `Bundle` of `type: message` whose first entry is a
    /// `MessageHeader` and whose remaining entries are `focus` resources of
    /// random types, which the header references by `fullUrl`.
    ///
    /// # Errors
    ///
    /// As [`message_with`](Self::message_with).
    pub fn message(&mut self, focus: usize) -> Result<R::Resource, Error> {
        // A message does not focus on its own envelope.
        let candidates: Vec<&'static str> = R::resource_types()
            .iter()
            .copied()
            .filter(|t| !matches!(*t, "Bundle" | "MessageHeader"))
            .collect();
        let types: Vec<&'static str> = (0..focus)
            .map(|_| self.rng.pick(&candidates).copied().unwrap_or("Patient"))
            .collect();
        self.message_with(&types)
    }

    /// A FHIR message whose focus resources have the given types, in order.
    ///
    /// The header's `focus` (`data` in DSTU2) lists every focus entry. Each
    /// entry's `fullUrl` is a `urn:uuid:`, so the Bundle is self-contained.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownResourceType`] for a type the release lacks, and
    /// [`Error::Exhausted`] if no assembled Bundle passed validation.
    pub fn message_with(&mut self, focus_types: &[&str]) -> Result<R::Resource, Error> {
        let mut reason = String::new();
        for _ in 0..self.options.max_attempts {
            match self.assemble_message(focus_types)? {
                Ok(bundle) => return Ok(bundle),
                Err(why) => reason = why,
            }
        }
        Err(Error::Exhausted {
            resource_type: "Bundle (message)".to_string(),
            attempts: self.options.max_attempts,
            reason,
        })
    }

    // ---- Assembly ---------------------------------------------------------

    /// One message attempt. The outer `Result` is a hard error (an unknown or
    /// exhausted focus type); the inner one says whether the Bundle validated.
    fn assemble_message(
        &mut self,
        focus_types: &[&str],
    ) -> Result<Result<R::Resource, String>, Error> {
        let header = self.resource("MessageHeader")?;
        let mut header = serde_json::to_value(&header).map_err(|e| Error::Exhausted {
            resource_type: "MessageHeader".into(),
            attempts: 1,
            reason: e.to_string(),
        })?;
        let mut focus = Vec::with_capacity(focus_types.len());
        for name in focus_types {
            let resource = self.resource(name)?;
            focus.push(serde_json::to_value(&resource).unwrap_or(Value::Null));
        }

        let header_url = primitive::urn_uuid(&mut self.rng);
        let focus_urls: Vec<String> = focus
            .iter()
            .map(|_| primitive::urn_uuid(&mut self.rng))
            .collect();

        // R3 onwards call the list `focus`; DSTU2 called it `data`.
        let focus_key = if meta::find(R::elements(), "MessageHeader.focus").is_some() {
            "focus"
        } else {
            "data"
        };
        if let Some(object) = header.as_object_mut() {
            if focus_urls.is_empty() {
                object.remove(focus_key);
            } else {
                let refs: Vec<Value> = focus_urls
                    .iter()
                    .map(|u| json!({ "reference": u }))
                    .collect();
                object.insert(focus_key.to_string(), Value::Array(refs));
            }
        }

        let mut entries = vec![json!({ "fullUrl": header_url, "resource": header })];
        for (url, resource) in focus_urls.iter().zip(focus) {
            entries.push(json!({ "fullUrl": url, "resource": resource }));
        }

        let mut bundle = Map::new();
        bundle.insert("resourceType".into(), json!("Bundle"));
        bundle.insert("id".into(), json!(primitive::id(&mut self.rng)));
        bundle.insert("meta".into(), Self::synthetic_meta());
        bundle.insert("type".into(), json!("message"));
        if meta::find(R::elements(), "Bundle.identifier").is_some() {
            bundle.insert(
                "identifier".into(),
                json!({ "system": "urn:ietf:rfc:3986", "value": primitive::urn_uuid(&mut self.rng) }),
            );
        }
        if meta::find(R::elements(), "Bundle.timestamp").is_some() {
            bundle.insert(
                "timestamp".into(),
                json!(primitive::date_time(&mut self.rng)),
            );
        }
        bundle.insert("entry".into(), Value::Array(entries));
        Ok(Self::check(Value::Object(bundle)))
    }

    /// The release's own spelling of `name`, or an error naming the release.
    fn lookup(name: &str) -> Result<&'static str, Error> {
        let types = R::resource_types();
        types
            .binary_search(&name)
            .ok()
            .and_then(|i| types.get(i).copied())
            .ok_or_else(|| Error::UnknownResourceType {
                release: R::LABEL,
                name: name.to_string(),
            })
    }

    /// Deserialize into the typed model and validate: the gate every output
    /// passes. On failure, the first problem, for [`Error::Exhausted`].
    fn check(json: Value) -> Result<R::Resource, String> {
        let resource: R::Resource =
            serde_json::from_value(sorted(json)).map_err(|e| e.to_string())?;
        match R::validate(&resource).first() {
            None => Ok(resource),
            Some(issue) => Err(format!("{}: {}", issue.path, issue.message)),
        }
    }

    /// One unchecked draw of `name` as FHIR JSON.
    fn draw(&mut self, name: &'static str) -> Result<Value, String> {
        self.stack.clear();
        let mut object = self
            .object(name, 0)
            .ok_or_else(|| format!("could not satisfy the required elements of {name}"))?;
        object.insert("resourceType".into(), json!(name));
        object.insert("id".into(), json!(primitive::id(&mut self.rng)));
        if meta::find(R::elements(), &format!("{name}.meta")).is_some() {
            object.insert("meta".into(), Self::synthetic_meta());
        }
        Ok(Value::Object(object))
    }

    /// The `meta` every generated resource carries: the HL7 `HTEST` security
    /// label and this crate's tag. A consumer that drops one still has the other.
    fn synthetic_meta() -> Value {
        json!({
            "security": [{
                "system": R::ACT_REASON_SYSTEM,
                "code": "HTEST",
                "display": "test health data",
            }],
            "tag": [{
                "system": SYNTHETIC_TAG_SYSTEM,
                "code": SYNTHETIC_TAG_CODE,
                "display": "Randomly generated synthetic data (fhir-fake)",
            }],
        })
    }

    // ---- The walk ---------------------------------------------------------

    /// The direct children of `path` in the `meta` table.
    fn children(path: &str) -> Vec<&'static ElementMeta> {
        let prefix = format!("{path}.");
        meta::elements_with_prefix(R::elements(), &prefix)
            .iter()
            .filter(|e| !e.path[prefix.len()..].contains('.') && e.max != "0")
            .collect()
    }

    /// Whether `path` has children in the table.
    fn has_children(path: &str) -> bool {
        !meta::elements_with_prefix(R::elements(), &format!("{path}.")).is_empty()
    }

    /// Whether to populate an optional element named `leaf` at `depth`.
    fn wants(&mut self, leaf: &str, depth: usize) -> bool {
        if depth >= self.options.max_depth {
            return false;
        }
        let fill = self.options.fill;
        let p = match leaf {
            "extension" | "id" => fill * 0.25,
            "text" => fill * 0.5,
            _ => fill,
        };
        self.rng.chance(p)
    }

    /// The members of the object at `path`, or `None` when a required member
    /// could not be produced (so an optional ancestor must be left out
    /// instead, or the draw abandoned).
    fn object(&mut self, path: &'static str, depth: usize) -> Option<Map<String, Value>> {
        // A limit too large to add the margin to is one no depth can pass.
        let limit = self.options.max_depth.checked_add(HARD_DEPTH_MARGIN);
        if limit.is_some_and(|limit| depth > limit) {
            return None;
        }
        let root = depth == 0;
        let children: Vec<&'static ElementMeta> = Self::children(path)
            .into_iter()
            .filter(|e| {
                let leaf = leaf(e.path);
                !(NEVER.contains(&leaf) || root && WRITTEN_AT_ROOT.contains(&leaf))
            })
            .collect();

        let mut object = Map::new();
        for child in &children {
            if child.min == 0 && !self.wants(leaf(child.path), depth) {
                continue;
            }
            match self.element(child, depth) {
                Some((key, value)) => {
                    object.insert(key, value);
                }
                None if child.min > 0 => return None,
                None => {}
            }
        }

        // `ele-1`: an element must have a value or children. An element `id`
        // or a bare `extension` does not count (the model checks for content
        // proper), so an object holding only those is topped up too. A
        // resource root is exempt — `resourceType`, `id` and `meta` are added
        // afterwards.
        if !root && !has_content(&object) {
            self.fill_one(&children, depth, &mut object);
            if !has_content(&object) {
                return None;
            }
        }
        fix_invariants(path, &mut object);
        Some(object)
    }

    /// Populate one optional child of an otherwise empty object, preferring
    /// primitives (the cheapest way to satisfy `ele-1`).
    fn fill_one(
        &mut self,
        children: &[&'static ElementMeta],
        depth: usize,
        object: &mut Map<String, Value>,
    ) {
        let mut candidates: Vec<&'static ElementMeta> = children
            .iter()
            .copied()
            .filter(|c| !matches!(leaf(c.path), "id" | "extension"))
            .collect();
        self.rng.shuffle(&mut candidates);
        candidates.sort_by_key(|c| !is_primitive(c));
        for candidate in candidates {
            if let Some((key, value)) = self.element(candidate, depth) {
                object.insert(key, value);
                return;
            }
        }
    }

    /// One element: its JSON key and value, or `None` if no value could be made.
    fn element(&mut self, element: &'static ElementMeta, depth: usize) -> Option<(String, Value)> {
        let leaf = leaf(element.path);
        let mut options = Self::kinds(element);
        // A choice tries its types in random order until one works.
        self.rng.shuffle(&mut options);
        for (key, kind) in options {
            let count = if element.is_multiple() {
                self.repeat(element)
            } else {
                1
            };
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                if let Some(value) = self.value(element, kind, leaf, depth) {
                    values.push(value);
                }
            }
            let needed = usize::try_from(element.min).unwrap_or(usize::MAX).max(1);
            if values.len() < needed {
                continue;
            }
            let value = if element.is_multiple() {
                Value::Array(values)
            } else {
                values.pop()?
            };
            return Some((key, value));
        }
        None
    }

    /// The (key, kind) pairs an element can take: one for a plain element, one
    /// per type for a `value[x]` choice.
    fn kinds(element: &'static ElementMeta) -> Vec<(String, Kind)> {
        let leaf = leaf(element.path);
        if let Some(target) = element.content_reference {
            return vec![(leaf.to_string(), Kind::Object(target))];
        }
        if element.is_choice() {
            let base = leaf.trim_end_matches("[x]");
            return element
                .types
                .iter()
                .map(|t| {
                    let code = fhir_type(t.code);
                    let key = format!("{base}{}", primitive::upper_first(code));
                    (key, Self::kind_of(code, t, None))
                })
                .collect();
        }
        element.types.first().map_or_else(Vec::new, |t| {
            let code = fhir_type(t.code);
            vec![(leaf.to_string(), Self::kind_of(code, t, Some(element.path)))]
        })
    }

    /// What a type code at `path` resolves to. `path` is `None` for a choice
    /// variant, whose children (if any) belong to the datatype.
    fn kind_of(code: &'static str, ty: &'static TypeRef, path: Option<&'static str>) -> Kind {
        match path {
            Some(path) if Self::has_children(path) => Kind::Object(path),
            _ if code.starts_with(|c: char| c.is_ascii_lowercase()) => Kind::Primitive(code),
            _ => Kind::Datatype(code, ty),
        }
    }

    /// How many entries to write for a repeating element.
    fn repeat(&mut self, element: &ElementMeta) -> usize {
        let lo = u64::from(element.min.max(1));
        // `max` is a count or `*` (unbounded). Anything else would be a
        // defect in the compiled-in table; treat it as unbounded rather than
        // guess, since the model's validation still has the last word.
        #[expect(
            clippy::manual_unwrap_or,
            reason = "RCA-IN-3: the invalid case is spelled out, not folded into a default; \
                      max_cardinality_is_a_count_or_star proves it unreachable"
        )]
        let cap = match element.max {
            "*" => u64::MAX,
            count => match count.parse::<u64>() {
                Ok(n) => n,
                Err(_) => u64::MAX,
            },
        };
        // The field is public, so the limit is applied here as well as in the
        // setter.
        let limit = self.options.max_repeat.min(Options::MAX_REPEAT);
        let wanted = u64::try_from(limit).unwrap_or(u64::MAX);
        let hi = wanted.max(lo).min(cap.max(lo));
        usize::try_from(self.rng.between(lo, hi)).unwrap_or(1)
    }

    /// One value of an element of the given kind.
    fn value(
        &mut self,
        element: &'static ElementMeta,
        kind: Kind,
        leaf: &str,
        depth: usize,
    ) -> Option<Value> {
        match kind {
            Kind::Object(path) => self.nested(path, depth),
            Kind::Primitive(code) => {
                let codes = element.binding.and_then(|b| b.value_set).and_then(R::codes);
                Some(primitive::value(
                    &mut self.rng,
                    code,
                    &Context { leaf, codes },
                ))
            }
            Kind::Datatype(code, ty) => match self.bound_coding(element, code) {
                Some(value) => Some(value),
                None => self.datatype(code, ty, depth),
            },
        }
    }

    /// A `Coding`, `CodeableConcept` or `CodeableReference` holding a code
    /// from the element's `required` value set. `None` when the element has
    /// no such binding, or its codes cannot be listed.
    fn bound_coding(&mut self, element: &ElementMeta, datatype: &str) -> Option<Value> {
        let binding = element
            .binding
            .filter(|b| b.strength == BindingStrength::Required)?;
        let codings = R::codings(binding.value_set?)?;
        if !matches!(datatype, "Coding" | "CodeableConcept" | "CodeableReference") {
            return None;
        }
        let (system, code) = self.rng.pick(codings).copied()?;
        let coding = json!({ "system": system, "code": code });
        Some(match datatype {
            "Coding" => coding,
            "CodeableConcept" => json!({ "coding": [coding] }),
            _ => json!({ "concept": { "coding": [coding] } }),
        })
    }

    /// The object at `path` one level down, unless it is already being
    /// expanded twice (a content-reference or datatype cycle).
    fn nested(&mut self, path: &'static str, depth: usize) -> Option<Value> {
        if self.stack.iter().filter(|p| **p == path).count() >= 2 {
            return None;
        }
        self.stack.push(path);
        let object = self.object(path, depth + 1);
        self.stack.pop();
        object.map(Value::Object)
    }

    /// A complex datatype: built directly where a walk would break an
    /// invariant, walked otherwise.
    fn datatype(
        &mut self,
        code: &'static str,
        ty: &'static TypeRef,
        depth: usize,
    ) -> Option<Value> {
        let rng = &mut self.rng;
        match code {
            // `ext-1`: a value or nested extensions, never both. A value.
            "Extension" => Some(json!({
                "url": format!("{EXAMPLE_BASE}/StructureDefinition/synthetic-{}", primitive::word(rng)),
                "valueString": primitive::text(rng),
            })),
            "Reference" => Some(self.reference(ty)),
            "Narrative" => Some(json!({ "status": "generated", "div": primitive::xhtml(rng) })),
            // `att-1`: data needs a contentType.
            "Attachment" => {
                let body = primitive::text(rng);
                Some(json!({
                    "contentType": "text/plain",
                    "data": primitive::base64(body.as_bytes()),
                    "title": body,
                }))
            }
            // Ordered so the period does not end before it starts. Both are UTC
            // with the same shape, so string order is time order.
            "Period" => {
                let mut ends = [primitive::date_time(rng), primitive::date_time(rng)];
                ends.sort();
                let [start, end] = ends;
                Some(json!({ "start": start, "end": end }))
            }
            // A nested resource only ever appears through `message`.
            "Resource" | "DomainResource" => None,
            q if QUANTITIES.contains(&q)
                && meta::find(R::elements(), &format!("{q}.value")).is_some() =>
            {
                Some(self.quantity(q))
            }
            _ if Self::has_children(code) => self.nested(code, depth),
            _ => None,
        }
    }

    /// A `Reference` to a resource type the element allows (any type when it
    /// allows `Resource`), with a random id. References are well-formed but
    /// dangle: nothing resolves them.
    fn reference(&mut self, ty: &TypeRef) -> Value {
        let types = R::resource_types();
        let allowed: Vec<&'static str> = ty
            .target_names()
            .filter(|n| types.binary_search(n).is_ok())
            .collect();
        let target = self
            .rng
            .pick(&allowed)
            .or_else(|| self.rng.pick(types))
            .copied()
            .unwrap_or("Patient");
        let mut object = Map::new();
        object.insert(
            "reference".into(),
            json!(format!("{target}/{}", primitive::id(&mut self.rng))),
        );
        if self.rng.chance(0.5) {
            object.insert("display".into(), json!(primitive::text(&mut self.rng)));
        }
        Value::Object(object)
    }

    /// A quantity of profile `kind`, UCUM-coded (or ISO 4217 for money) so
    /// `qty-3` holds. Only members the release defines are written.
    fn quantity(&mut self, kind: &str) -> Value {
        let (system, units): (&str, &[(&str, &str)]) = match kind {
            "Age" => (
                UCUM,
                &[
                    ("a", "years"),
                    ("mo", "months"),
                    ("wk", "weeks"),
                    ("d", "days"),
                ],
            ),
            "Duration" => (
                UCUM,
                &[
                    ("s", "seconds"),
                    ("min", "minutes"),
                    ("h", "hours"),
                    ("d", "days"),
                ],
            ),
            "Distance" => (
                UCUM,
                &[("m", "metres"), ("km", "kilometres"), ("cm", "centimetres")],
            ),
            "Count" => (UCUM, &[("1", "1")]),
            "MoneyQuantity" => ("urn:iso:std:iso:4217", &[("USD", "USD"), ("EUR", "EUR")]),
            _ => (
                UCUM,
                &[
                    ("mg", "mg"),
                    ("mL", "mL"),
                    ("kg", "kg"),
                    ("mm[Hg]", "mmHg"),
                    ("/min", "/min"),
                    ("%", "%"),
                ],
            ),
        };
        let (code, unit) = self.rng.pick(units).copied().unwrap_or(("1", "1"));
        let value = if kind == "Count" {
            json!(self.rng.between(1, 50))
        } else {
            primitive::decimal(&mut self.rng, 500)
        };
        let mut object = Map::new();
        for (member, v) in [
            ("value", value),
            ("unit", json!(unit)),
            ("system", json!(system)),
            ("code", json!(code)),
        ] {
            if meta::find(R::elements(), &format!("{kind}.{member}")).is_some() {
                object.insert(member.into(), v);
            }
        }
        Value::Object(object)
    }
}

/// An element's last path segment: `"Patient.contact.name"` → `"name"`.
fn leaf(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// Whether an object has a member other than an element `id` or `extension`.
fn has_content(object: &Map<String, Value>) -> bool {
    object.keys().any(|k| k != "id" && k != "extension")
}

/// Whether an element's (first) type is a primitive.
fn is_primitive(element: &ElementMeta) -> bool {
    element.content_reference.is_none()
        && element
            .types
            .first()
            .is_some_and(|t| fhir_type(t.code).starts_with(|c: char| c.is_ascii_lowercase()))
}

/// Map a FHIRPath system type (R4 onwards writes these on `id`, `url` and
/// similar infrastructure elements) to the FHIR primitive it stands for.
fn fhir_type(code: &'static str) -> &'static str {
    match code.strip_prefix("http://hl7.org/fhirpath/System.") {
        Some("Boolean") => "boolean",
        Some("Integer") => "integer",
        Some("Decimal") => "decimal",
        Some("Date") => "date",
        Some("DateTime") => "dateTime",
        Some("Time") => "time",
        Some(_) => "string",
        None => code,
    }
}

/// Repair the two co-occurrence invariants a walk can break.
fn fix_invariants(path: &str, object: &mut Map<String, Value>) {
    match path {
        // `inv-1`: exactly one of value[x], resource, part. Prefer a value.
        "Parameters.parameter" => {
            if object.keys().any(|k| k.starts_with("value")) {
                object.remove("part");
                object.remove("resource");
            } else if object.contains_key("part") {
                object.remove("resource");
            } else if !object.contains_key("resource") {
                object.insert("valueString".into(), json!("synthetic"));
            }
        }
        // `drq-1`: exactly one of path and searchParam. Keep the path.
        "DataRequirement.codeFilter" | "DataRequirement.dateFilter" => {
            if object.contains_key("path") {
                object.remove("searchParam");
            } else if !object.contains_key("searchParam") {
                object.insert("path".into(), json!("code"));
            }
        }
        _ => {}
    }
}

/// `value` with every object's keys in order.
///
/// Resources nested in another (`Bundle.entry.resource`, `contained`) stay
/// untyped JSON in the model, so their key order is whatever `serde_json` keeps:
/// sorted by default, insertion order once anything in the build enables
/// `preserve_order` (the `fhir` facade's database features do). Sorting here
/// keeps one seed giving one sequence of bytes either way.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `repeat` treats a `max` that is neither `*` nor a count as unbounded;
    /// this proves no compiled-in table contains one.
    fn max_is_a_count_or_star<R: FakeRelease>() {
        for element in R::elements() {
            assert!(
                element.max == "*" || element.max.parse::<u64>().is_ok(),
                "{} {}: max {:?}",
                R::LABEL,
                element.path,
                element.max
            );
        }
    }

    #[test]
    fn max_cardinality_is_a_count_or_star() {
        #[cfg(feature = "r2")]
        max_is_a_count_or_star::<crate::r2::R2>();
        #[cfg(feature = "r3")]
        max_is_a_count_or_star::<crate::r3::R3>();
        #[cfg(feature = "r4")]
        max_is_a_count_or_star::<crate::r4::R4>();
        #[cfg(feature = "r4b")]
        max_is_a_count_or_star::<crate::r4b::R4B>();
        #[cfg(feature = "r5")]
        max_is_a_count_or_star::<crate::r5::R5>();
        #[cfg(feature = "r6")]
        max_is_a_count_or_star::<crate::r6::R6>();
    }

    #[test]
    fn leaves_and_system_types() {
        assert_eq!(leaf("Patient.contact.name"), "name");
        assert_eq!(leaf("Patient"), "Patient");
        assert_eq!(fhir_type("http://hl7.org/fhirpath/System.String"), "string");
        assert_eq!(
            fhir_type("http://hl7.org/fhirpath/System.Boolean"),
            "boolean"
        );
        assert_eq!(fhir_type("dateTime"), "dateTime");
    }

    #[test]
    fn parameters_keep_exactly_one_of_value_resource_part() {
        let mut both = Map::new();
        both.insert("name".into(), json!("n"));
        both.insert("valueString".into(), json!("v"));
        both.insert("part".into(), json!([]));
        fix_invariants("Parameters.parameter", &mut both);
        assert!(both.contains_key("valueString") && !both.contains_key("part"));

        let mut neither = Map::new();
        neither.insert("name".into(), json!("n"));
        fix_invariants("Parameters.parameter", &mut neither);
        assert!(neither.contains_key("valueString"));
    }

    #[test]
    fn data_requirement_filters_get_a_path_when_they_have_neither() {
        let mut filter = Map::new();
        filter.insert("code".into(), json!([]));
        fix_invariants("DataRequirement.dateFilter", &mut filter);
        assert_eq!(filter["path"], "code");
    }

    #[test]
    fn data_requirement_filters_keep_path_over_search_param() {
        let mut filter = Map::new();
        filter.insert("path".into(), json!("code"));
        filter.insert("searchParam".into(), json!("code"));
        fix_invariants("DataRequirement.codeFilter", &mut filter);
        assert!(filter.contains_key("path") && !filter.contains_key("searchParam"));
    }
}
