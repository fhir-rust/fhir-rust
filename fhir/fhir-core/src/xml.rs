//! FHIR XML serialization (feature `xml`).
//!
//! FHIR XML differs from JSON: a primitive is `<field value="…"/>`, an element's
//! `id` (and an extension's `url`) are XML attributes, complex elements nest, and
//! repeating elements are simply repeated. This module converts between a
//! resource and FHIR XML by way of `serde_json::Value`, driven by a release's
//! [`crate::meta`] table (to know an element's type and cardinality when
//! reading string attributes back into typed JSON).
//!
//! The conversion is the same in every release, so it lives here and takes the
//! table as an argument. Use [`r4::xml`](crate::r4::xml) or
//! [`r5::xml`](crate::r5::xml) rather than calling this directly.
//!
//! Scope: this handles primitives, primitive extensions (`_field`) and `id`
//! attributes, complex elements, arrays, element `id` and extension `url`
//! attributes, `value[x]` choices, and embedded/contained resources
//! (`Bundle.entry.resource`, `Parameters.parameter.resource`, `contained`),
//! and `Narrative.div`, which JSON holds as a string and XML as an XHTML
//! element. Its markup is copied unchanged and is not sanitized.
//!
//! The reader refuses what it cannot represent rather than dropping it: text
//! outside a narrative, elements of other namespaces, unexpected attributes,
//! and document type declarations. Comments and processing instructions
//! outside a narrative are ignored.

use ::serde::Serialize;
use ::serde::de::DeserializeOwned;
use ::serde_json::{Map, Value};
use quick_xml::XmlVersion;
use quick_xml::events::attributes::Attribute;
use std::collections::HashMap;

mod narrative;
mod order;
use order::Order;

use crate::meta::{ElementMeta, is_datatype, resolve as element_meta, resolve_content_reference};

const FHIR_NS: &str = "http://hl7.org/fhir";
/// The namespace of `Narrative.div`.
const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";
/// The XML Schema Instance namespace permitted for `xsi:*` attributes.
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// FHIR primitive type codes whose JSON form is a number.
fn is_number_type(code: &str) -> bool {
    crate::meta::json_kind(code) == crate::meta::JsonKind::Number
}

/// Whether a FHIR type code names a primitive datatype (all FHIR primitive
/// codes start with a lowercase letter; complex datatypes, `Element`,
/// `BackboneElement`, and `Resource` start with an uppercase letter).
fn is_primitive_type(code: &str) -> bool {
    !code.is_empty() && code.chars().next().is_some_and(char::is_lowercase)
}

// ---- Writing -----------------------------------------------------------------

/// The order in which a typed resource declares its elements.
pub struct ElementOrder(Order);

impl ElementOrder {
    /// The order `resource` serializes its members in.
    #[must_use]
    pub fn of<T: Serialize>(resource: &T) -> Self {
        ElementOrder(Order::of(resource))
    }
}

/// Serialize a resource to a FHIR XML string.
///
/// Elements are written in the order `resource` serializes its members. The
/// models declare their fields in the order FHIR® XML requires (R6.15). A
/// `serde_json::Value` does not keep that order, and the models hold some
/// embedded resources (`Bundle.entry.resource`) as one, so call a release's
/// own `to_xml` (`fhir::r5::xml::to_xml`), which restores it.
///
/// This cannot fail, so a `Narrative.div` that is not a well-formed XHTML
/// `<div>` is written as the text of one, and `Narrative._div`, which XML has
/// no place for, is left out. A character XML forbids, such as U+0001, is
/// written as U+FFFD. Use [`try_to_xml`] to be told instead.
#[must_use]
pub fn to_xml<T: Serialize>(resource: &T, resource_type: &str) -> String {
    to_xml_with(resource, resource_type, |_| None)
}

/// As [`to_xml`], asking `typed` for the element order of the resource and of
/// every resource embedded in it. `typed` is given one as JSON and returns
/// `None` if it cannot tell, which leaves the order as serialized.
#[must_use]
pub fn to_xml_with<T: Serialize>(
    resource: &T,
    resource_type: &str,
    typed: fn(&Value) -> Option<ElementOrder>,
) -> String {
    let value = ::serde_json::to_value(resource).unwrap_or(Value::Null);
    let empty = Map::new();
    let obj = value.as_object().unwrap_or(&empty);
    let mut out = String::new();
    let mut order = Order::of(resource);
    if let Some(ElementOrder(declared)) = typed(&value) {
        order = declared;
    }
    order_embedded(&value, &mut order, typed);
    write_complex(&mut out, resource_type, obj, &order, true, true);
    out
}

/// As [`to_xml`], refusing a resource that XML cannot represent.
///
/// # Errors
/// Returns an error if the resource does not serialize, if a value holds a
/// character XML forbids (a control character other than tab, line feed and
/// carriage return, U+FFFE or U+FFFF), if a `Narrative.div` is not a
/// well-formed XHTML `<div>`, or if one has a `_div` sibling.
pub fn try_to_xml<T: Serialize>(resource: &T, resource_type: &str) -> Result<String, XmlError> {
    try_to_xml_with(resource, resource_type, |_| None)
}

/// As [`to_xml_with`], refusing what [`try_to_xml`] refuses.
///
/// # Errors
/// As [`try_to_xml`].
pub fn try_to_xml_with<T: Serialize>(
    resource: &T,
    resource_type: &str,
    typed: fn(&Value) -> Option<ElementOrder>,
) -> Result<String, XmlError> {
    let value = ::serde_json::to_value(resource)
        .map_err(|_| XmlError::Custom("the resource does not serialize".into()))?;
    check_writable(&value)?;
    Ok(to_xml_with(resource, resource_type, typed))
}

/// Refuse a value holding a narrative that cannot be written as it is, or a
/// character no XML document can hold.
fn check_writable(value: &Value) -> Result<(), XmlError> {
    match value {
        Value::String(text) => check_characters(text),
        Value::Array(items) => items.iter().try_for_each(check_writable),
        Value::Object(members) => members.iter().try_for_each(|(key, child)| match child {
            Value::String(div) if key == NARRATIVE_DIV => narrative::checked(div).map(|_| ()),
            Value::Null => Ok(()),
            _ if key.strip_prefix('_') == Some(NARRATIVE_DIV) => Err(XmlError::Custom(
                "Narrative._div has no place in FHIR XML".into(),
            )),
            child => check_writable(child),
        }),
        _ => Ok(()),
    }
}

/// Refuse a character outside XML 1.0's `Char`. The text is not quoted: it is
/// data from the document.
fn check_characters(text: &str) -> Result<(), XmlError> {
    match text.chars().find(|&c| !narrative::is_xml_char(c)) {
        Some(c) => Err(XmlError::Custom(format!(
            "character U+{:04X} is not allowed in XML",
            u32::from(c)
        ))),
        None => Ok(()),
    }
}

/// Give every resource embedded below `value` the order its type declares.
fn order_embedded(value: &Value, order: &mut Order, typed: fn(&Value) -> Option<ElementOrder>) {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                if let Some(order) = order.item_mut(i) {
                    order_embedded(item, order, typed);
                }
            }
        }
        Value::Object(members) => {
            for (key, child) in members {
                let Some(order) = order.member_mut(key) else {
                    continue;
                };
                if RESOURCE_SLOTS.contains(&key.as_str()) {
                    match child {
                        Value::Array(items) => {
                            for (i, item) in items.iter().enumerate() {
                                if let (Some(order), Some(ElementOrder(declared))) =
                                    (order.item_mut(i), typed(item))
                                {
                                    *order = declared;
                                }
                            }
                        }
                        _ => {
                            if let Some(ElementOrder(declared)) = typed(child) {
                                *order = declared;
                            }
                        }
                    }
                }
                order_embedded(child, order, typed);
            }
        }
        _ => {}
    }
}

fn write_attribute(out: &mut String, name: &str, value: &str) {
    // [`try_to_xml`] has refused these already. The writer that cannot fail
    // replaces them, so that what it writes is still XML.
    let value: String = value
        .chars()
        .map(|c| {
            if narrative::is_xml_char(c) {
                c
            } else {
                '\u{FFFD}'
            }
        })
        .collect();
    let attribute = Attribute::from((name, value.as_str()));
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    out.push_str(&attribute.value);
    out.push('"');
}

fn scalar_str(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        Value::Bool(true) => Some("true"),
        Value::Bool(false) => Some("false"),
        Value::Number(n) => Some(n.as_str()),
        _ => None,
    }
}

fn write_complex(
    out: &mut String,
    name: &str,
    obj: &Map<String, Value>,
    order: &Order,
    write_xmlns: bool,
    is_resource: bool,
) {
    // Attributes: element id (except on a Resource, where id is a child),
    // and an extension's url.
    let mut consumed_url = false;
    let mut consumed_id = false;
    out.push('<');
    out.push_str(name);
    if write_xmlns {
        write_attribute(out, "xmlns", FHIR_NS);
    }
    if is_extension(name)
        && let Some(Value::String(url)) = obj.get("url")
    {
        write_attribute(out, "url", url);
        consumed_url = true;
    }
    if !is_resource && let Some(Value::String(id)) = obj.get("id") {
        write_attribute(out, "id", id);
        consumed_id = true;
    }

    let mut opened = false;
    let mut open = |out: &mut String| {
        if !opened {
            out.push('>');
            opened = true;
        }
    };
    for (k, value) in members(obj, order) {
        // On a resource `resourceType` is the element name; elsewhere it is an
        // element like any other.
        if (is_resource && k == "resourceType")
            || (consumed_url && k == "url")
            || (consumed_id && k == "id")
        {
            continue;
        }
        if let Some(base) = k.strip_prefix('_') {
            // Merged when the base primitive key is visited.
            if obj.contains_key(base) || base == NARRATIVE_DIV {
                continue;
            }
            open(out);
            write_primitive_pair(out, base, None, Some(value), order.member(k));
            continue;
        }
        open(out);
        if let Some(div) = narrative_div(k, value) {
            narrative::write(out, div);
            continue;
        }
        let ext_key = format!("_{k}");
        if let Some(ext) = obj.get(&ext_key) {
            write_primitive_pair(out, k, Some(value), Some(ext), order.member(&ext_key));
        } else {
            write_child(out, k, value, order.member(k));
        }
    }
    if !opened {
        out.push_str("/>");
        return;
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

/// An object's members in serialization order, then any `order` does not name.
fn members<'a>(obj: &'a Map<String, Value>, order: &Order) -> Vec<(&'a str, &'a Value)> {
    let mut listed: Vec<(&str, &Value)> = order
        .names()
        .filter_map(|name| obj.get_key_value(name))
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    if listed.len() < obj.len() {
        let named: std::collections::HashSet<&str> = order.names().collect();
        listed.extend(
            obj.iter()
                .filter(|(k, _)| !named.contains(k.as_str()))
                .map(|(k, v)| (k.as_str(), v)),
        );
    }
    listed
}

/// Write a primitive and its `_field` sibling, whose order is `ext_order`.
fn write_primitive_pair(
    out: &mut String,
    key: &str,
    val: Option<&Value>,
    ext: Option<&Value>,
    ext_order: &Order,
) {
    match (val, ext) {
        (Some(Value::Array(vals)), Some(Value::Array(exts))) => {
            for i in 0..vals.len().max(exts.len()) {
                let v = vals.get(i).filter(|v| !v.is_null());
                let e = exts.get(i).and_then(Value::as_object);
                write_one_primitive(out, key, v, e, ext_order.item(i));
            }
        }
        (Some(Value::Array(vals)), None) => {
            for v in vals {
                write_one_primitive(out, key, (!v.is_null()).then_some(v), None, &Order::Leaf);
            }
        }
        (None, Some(Value::Array(exts))) => {
            for (i, e) in exts.iter().enumerate() {
                write_one_primitive(out, key, None, e.as_object(), ext_order.item(i));
            }
        }
        _ => {
            let v = val.filter(|v| !v.is_null());
            let e = ext.and_then(Value::as_object);
            write_one_primitive(out, key, v, e, ext_order);
        }
    }
}

fn write_one_primitive(
    out: &mut String,
    key: &str,
    val: Option<&Value>,
    ext: Option<&Map<String, Value>>,
    order: &Order,
) {
    let val_str = val.and_then(scalar_str);
    if val_str.is_none() && ext.is_none() {
        return;
    }
    out.push('<');
    out.push_str(key);
    if let Some(Value::String(id)) = ext.and_then(|e| e.get("id")) {
        write_attribute(out, "id", id);
    }
    if let Some(s) = val_str {
        write_attribute(out, "value", s);
    }
    let mut opened = false;
    if let Some(e) = ext {
        for (ck, cv) in members(e, order) {
            if ck == "id" {
                continue;
            }
            if !opened {
                out.push('>');
                opened = true;
            }
            write_child(out, ck, cv, order.member(ck));
        }
    }
    if opened {
        out.push_str("</");
        out.push_str(key);
        out.push('>');
    } else {
        out.push_str("/>");
    }
}

/// Whether the element is an `Extension`, which in every release is exactly the
/// ones with these names. FHIR XML writes their `url` as an attribute; any
/// other element's `url` is a child.
fn is_extension(name: &str) -> bool {
    name == "extension" || name == "modifierExtension"
}

/// The name of the element typed `xhtml`, in every release. No other element
/// has this name.
const NARRATIVE_DIV: &str = "div";

/// The string in `value` if `key` names a narrative's `<div>`.
fn narrative_div<'v>(key: &str, value: &'v Value) -> Option<&'v str> {
    value.as_str().filter(|_| key == NARRATIVE_DIV)
}

/// The names of the elements typed `Resource`, in every release.
const RESOURCE_SLOTS: [&str; 4] = ["contained", "issues", "outcome", "resource"];

fn write_child(out: &mut String, key: &str, value: &Value, order: &Order) {
    match value {
        Value::Null => {}
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                write_child(out, key, item, order.item(i));
            }
        }
        Value::Object(o) => {
            // The slot says so, not the object: `ExampleScenario.instance` has a
            // string `resourceType` of its own.
            if RESOURCE_SLOTS.contains(&key)
                && let Some(Value::String(rt)) = o.get("resourceType")
            {
                // Embedded FHIR resource (`Bundle.entry.resource`,
                // `Parameters.parameter.resource`, `contained`): FHIR XML wraps
                // the typed resource element inside `<key><ResourceType>...</ResourceType></key>`.
                out.push('<');
                out.push_str(key);
                out.push('>');
                write_complex(out, rt, o, order, false, true);
                out.push_str("</");
                out.push_str(key);
                out.push('>');
            } else {
                write_complex(out, key, o, order, false, false);
            }
        }
        scalar => {
            if let Some(s) = scalar_str(scalar) {
                out.push('<');
                out.push_str(key);
                write_attribute(out, "value", s);
                out.push_str("/>");
            }
        }
    }
}

// ---- Reading -----------------------------------------------------------------

/// The error type for the XML reader.
///
/// `#[non_exhaustive]` because a reader gains failure modes over time and a
/// caller should not have to recompile to keep matching. `TooDeep` was added
/// after publication precisely this way — without the attribute, the next one
/// forces another breaking release.
#[derive(Debug)]
#[non_exhaustive]
pub enum XmlError {
    /// Malformed XML.
    Xml(quick_xml::Error),
    /// The parsed value did not deserialize into the target type.
    Deserialize(String),
    /// A structural problem (e.g. no root element).
    Custom(String),
    /// The document nests deeper than [`MAX_DEPTH`].
    TooDeep {
        /// The limit that was exceeded.
        limit: usize,
    },
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XmlError::Xml(e) => write!(f, "XML error: {e}"),
            XmlError::Deserialize(m) | XmlError::Custom(m) => f.write_str(m),
            XmlError::TooDeep { limit } => {
                write!(f, "XML nests deeper than the limit of {limit} elements")
            }
        }
    }
}

impl std::error::Error for XmlError {}

impl From<quick_xml::Error> for XmlError {
    fn from(e: quick_xml::Error) -> Self {
        XmlError::Xml(e)
    }
}

/// How deeply elements may nest before the reader gives up.
///
/// The reader descends once per nested element, so without a bound a
/// document supplies its own recursion depth. That is not theoretical: at
/// roughly 2,700 levels — about 160 KB of XML — this overflowed the stack
/// and aborted the process. A stack overflow is not a catchable panic, so a
/// caller cannot contain it; one request ends the process.
///
/// 128 matches the limit `serde_json` applies to the JSON path, so both
/// entry points refuse the same documents. Real FHIR nests an order of
/// magnitude shallower — the deepest published examples are around 15 —
/// and a document past this point is far likelier to be hostile than
/// clinical.
pub const MAX_DEPTH: usize = 128;

/// The name an element has in FHIR: its local name, once its prefix is
/// resolved, and whether it is XHTML.
///
/// `<f:active>` and `<active>` are the same element when both are bound to the
/// FHIR namespace. Reading the tag as spelled filed `f:active` under a name no
/// resource has, and the value was dropped without an error. An element from
/// any other namespace is refused for the same reason.
fn element_name<'n>(
    reader: &quick_xml::NsReader<&[u8]>,
    tag: quick_xml::name::QName<'n>,
    require_ns: bool,
) -> Result<(&'n str, bool, bool), XmlError> {
    use quick_xml::name::{Namespace, ResolveResult};
    let (namespace, local) = reader.resolver().resolve_element(tag);
    let (xhtml, bound_fhir) = match namespace {
        ResolveResult::Bound(Namespace(FHIR_NS)) => (false, true),
        ResolveResult::Unbound if !require_ns => (false, false),
        ResolveResult::Bound(Namespace(XHTML_NS)) => (true, false),
        _ => {
            return Err(XmlError::Custom(format!(
                "element <{}> is not in the FHIR namespace",
                tag.as_ref()
            )));
        }
    };
    Ok((local.into_inner(), xhtml, bound_fhir))
}

/// Parse a FHIR XML string into a resource.
///
/// # Errors
/// Returns an error if the XML is malformed or does not deserialize into `T`.
pub fn from_xml<T: DeserializeOwned>(
    table: &'static [ElementMeta],
    xml: &str,
) -> Result<T, XmlError> {
    let value = xml_to_value(table, xml)?;
    ::serde_json::from_value(value).map_err(|e| XmlError::Deserialize(e.to_string()))
}

/// Parse FHIR XML into a `serde_json::Value` (a resource object).
///
/// # Errors
/// Returns an error if the XML is malformed.
pub fn xml_to_value(table: &'static [ElementMeta], xml: &str) -> Result<Value, XmlError> {
    use quick_xml::events::Event;
    check_characters(xml)?;
    let mut reader = quick_xml::NsReader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut version = XmlVersion::Implicit1_0;

    // Find the root start element (the resourceType).
    let (root, is_empty) = loop {
        match reader.read_event()? {
            Event::Decl(decl) => version = decl.xml_version()?,
            Event::DocType(_) => {
                return Err(XmlError::Custom(
                    "DOCTYPE declarations are forbidden in FHIR XML".into(),
                ));
            }
            Event::Start(e) => break (e, false),
            Event::Empty(e) => break (e, true),
            Event::Comment(_) | Event::PI(_) => {}
            Event::Text(t) if narrative::is_white_space(&t) => {}
            Event::Text(_) | Event::CData(_) => {
                return Err(XmlError::Custom(
                    "unexpected text before root element".into(),
                ));
            }
            Event::Eof => return Err(XmlError::Custom("no root element".into())),
            Event::End(_) | Event::GeneralRef(_) => {
                return Err(XmlError::Custom(
                    "unexpected markup before root element".into(),
                ));
            }
        }
    };
    let tag = root.name();
    let (name, xhtml, require_ns) = element_name(&reader, tag, false)?;
    if xhtml {
        return Err(XmlError::Custom(
            "the root element is not in the FHIR namespace".into(),
        ));
    }
    // Validate root attributes (malformed XML attributes must return XmlError::Xml).
    // FHIR® XML carries `id` as a child element, never as a root attribute, so
    // an attribute other than a namespace declaration or `xsi:*` is refused
    // rather than dropped: silently discarding a client's `id` is worse than
    // rejecting it.
    let _ = read_attrs(&reader, &root, version, AttrScope::Root)?;
    let mut obj = Map::new();
    obj.insert("resourceType".to_string(), Value::String(name.to_owned()));
    if !is_empty {
        read_children(
            table,
            &mut reader,
            tag.as_ref(),
            name,
            &mut obj,
            0,
            version,
            require_ns,
        )?;
    }
    // Reject trailing roots or non-whitespace content after the root closes.
    loop {
        match reader.read_event()? {
            Event::Eof => break,
            Event::Comment(_) | Event::PI(_) => {}
            Event::Text(t) if narrative::is_white_space(&t) => {}
            _ => {
                return Err(XmlError::Custom(
                    "unexpected trailing content after root element".into(),
                ));
            }
        }
    }
    Ok(Value::Object(obj))
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AttrScope {
    /// A resource's own element, which takes no attributes of its own.
    Root,
    Element,
    /// `extension` or `modifierExtension`, the elements with a `url` attribute.
    Extension,
}

#[derive(Default)]
struct ElementAttributes {
    id: Option<String>,
    url: Option<String>,
    value: Option<String>,
}

fn read_attrs(
    reader: &quick_xml::NsReader<&[u8]>,
    e: &quick_xml::events::BytesStart,
    version: XmlVersion,
    scope: AttrScope,
) -> Result<ElementAttributes, XmlError> {
    use quick_xml::name::{Namespace, ResolveResult};
    let mut attrs = ElementAttributes::default();
    let mut unexpected: Option<String> = None;
    // Normalize every attribute first so malformed XML (a duplicate attribute,
    // a bad escape) still reports as `XmlError::Xml` before checking names.
    for attr in e.attributes() {
        let attr = attr.map_err(quick_xml::Error::from)?;
        let value = attr.normalized_value(version)?;
        // A character reference (`&#1;`) is no way around the rule.
        check_characters(&value)?;
        let key = attr.key.as_ref();
        match key {
            "id" if scope != AttrScope::Root => attrs.id = Some(value.into_owned()),
            "url" if scope == AttrScope::Extension => attrs.url = Some(value.into_owned()),
            "value" if scope != AttrScope::Root => attrs.value = Some(value.into_owned()),
            "xmlns" => {}
            _ if key.starts_with("xmlns:") => {}
            _ => {
                let (ns, _) = reader.resolver().resolve_attribute(attr.key);
                if !matches!(ns, ResolveResult::Bound(Namespace(XSI_NS))) && unexpected.is_none() {
                    unexpected = Some(key.to_owned());
                }
            }
        }
    }
    if let Some(key) = unexpected {
        let where_in = if scope == AttrScope::Root {
            " on the root element"
        } else {
            ""
        };
        return Err(XmlError::Custom(format!(
            "unexpected attribute `{key}`{where_in}"
        )));
    }
    Ok(attrs)
}

struct PrimItem {
    value: Option<Value>,
    ext: Option<Value>,
}

enum ReadChild {
    Complex(Value),
    Primitive(PrimItem),
}

/// Read child elements of a complex element into `obj`, until the matching end
/// tag. Returns whether any child elements were present.
#[allow(clippy::too_many_arguments)]
fn read_children(
    table: &'static [ElementMeta],
    reader: &mut quick_xml::NsReader<&[u8]>,
    elem_name: &str,
    context: &str,
    obj: &mut Map<String, Value>,
    depth: usize,
    version: XmlVersion,
    require_ns: bool,
) -> Result<bool, XmlError> {
    use quick_xml::events::Event;
    if depth > MAX_DEPTH {
        return Err(XmlError::TooDeep { limit: MAX_DEPTH });
    }
    let context = resolve_content_reference(table, context);
    let mut has_children = false;
    let mut repeating_prims: HashMap<String, Vec<PrimItem>> = HashMap::new();
    let mut repeating_order: Vec<String> = Vec::new();
    loop {
        let (start, is_empty) = match reader.read_event()? {
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(e) if e.name().as_ref() == elem_name => break,
            Event::Eof => {
                return Err(XmlError::Custom(
                    "unexpected end of XML inside element".into(),
                ));
            }
            Event::Comment(_) | Event::PI(_) => continue,
            Event::Text(t) if narrative::is_white_space(&t) => continue,
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => {
                return Err(XmlError::Custom(format!(
                    "text inside <{elem_name}>, where FHIR XML allows only elements"
                )));
            }
            Event::End(_) | Event::Decl(_) | Event::DocType(_) => {
                return Err(XmlError::Custom(format!(
                    "unexpected markup inside <{elem_name}>"
                )));
            }
        };
        // Resolved before the children are read, while its bindings are in scope.
        let (child_name, xhtml, _) = element_name(reader, start.name(), require_ns)?;
        if xhtml && !(context == "Narrative" && child_name == NARRATIVE_DIV) {
            return Err(XmlError::Custom(format!(
                "XHTML element <{child_name}> outside a narrative"
            )));
        }
        let name = (child_name, xhtml);
        let (child, multiple) = read_element(
            table,
            reader,
            context,
            (&start, name),
            is_empty,
            depth + 1,
            version,
            require_ns,
        )?;
        match child {
            ReadChild::Complex(val) => insert_child(obj, child_name, val, multiple),
            ReadChild::Primitive(item) => {
                if multiple {
                    if !repeating_prims.contains_key(child_name) {
                        repeating_order.push(child_name.to_owned());
                    }
                    repeating_prims
                        .entry(child_name.to_owned())
                        .or_default()
                        .push(item);
                } else {
                    if let Some(v) = item.value {
                        insert_child(obj, child_name, v, false);
                    }
                    if let Some(e) = item.ext {
                        let ext_key = format!("_{child_name}");
                        insert_child(obj, &ext_key, e, false);
                    }
                }
            }
        }
        has_children = true;
    }
    for name in repeating_order {
        if let Some(items) = repeating_prims.remove(&name) {
            if items.iter().any(|it| it.value.is_some()) {
                let vals = items
                    .iter()
                    .map(|it| it.value.clone().unwrap_or(Value::Null))
                    .collect();
                obj.insert(name.clone(), Value::Array(vals));
            }
            if items.iter().any(|it| it.ext.is_some()) {
                let exts = items
                    .into_iter()
                    .map(|it| it.ext.unwrap_or(Value::Null))
                    .collect();
                obj.insert(format!("_{name}"), Value::Array(exts));
            }
        }
    }
    Ok(has_children)
}

/// Read an embedded FHIR resource container (`<resource><Patient>...</Patient></resource>`
/// or `<contained><Patient>...</Patient></contained>`), returning the unwrapped
/// resource object with its `resourceType`.
fn read_embedded_resource(
    table: &'static [ElementMeta],
    reader: &mut quick_xml::NsReader<&[u8]>,
    container_name: &str,
    depth: usize,
    version: XmlVersion,
    require_ns: bool,
) -> Result<Value, XmlError> {
    use quick_xml::events::Event;
    if depth > MAX_DEPTH {
        return Err(XmlError::TooDeep { limit: MAX_DEPTH });
    }
    let (inner, inner_empty) = loop {
        match reader.read_event()? {
            Event::Start(e) => break (e, false),
            Event::Empty(e) => break (e, true),
            Event::Comment(_) | Event::PI(_) => {}
            Event::Text(t) if narrative::is_white_space(&t) => {}
            Event::End(e) if e.name().as_ref() == container_name => {
                return Err(XmlError::Custom(format!(
                    "empty embedded resource container <{container_name}>"
                )));
            }
            Event::Eof => {
                return Err(XmlError::Custom(
                    "unexpected end of XML inside embedded resource".into(),
                ));
            }
            _ => {
                return Err(XmlError::Custom(
                    "unexpected markup inside embedded resource container".into(),
                ));
            }
        }
    };
    let tag = inner.name();
    let (rt, xhtml, inner_fhir) = element_name(reader, tag, require_ns)?;
    if xhtml {
        return Err(XmlError::Custom(
            "an embedded resource is not in the FHIR namespace".into(),
        ));
    }
    let _ = read_attrs(reader, &inner, version, AttrScope::Root)?;
    let mut res_obj = Map::new();
    res_obj.insert("resourceType".to_string(), Value::String(rt.to_owned()));
    if !inner_empty {
        read_children(
            table,
            reader,
            tag.as_ref(),
            rt,
            &mut res_obj,
            depth + 1,
            version,
            require_ns || inner_fhir,
        )?;
    }
    // Consume the closing container tag (`</resource>` or `</contained>`).
    loop {
        match reader.read_event()? {
            Event::End(e) if e.name().as_ref() == container_name => break,
            Event::Comment(_) | Event::PI(_) => {}
            Event::Text(t) if narrative::is_white_space(&t) => {}
            Event::Eof => {
                return Err(XmlError::Custom(
                    "unexpected end of XML waiting for closing resource container".into(),
                ));
            }
            _ => {
                return Err(XmlError::Custom(format!(
                    "unexpected extra content inside <{container_name}>"
                )));
            }
        }
    }
    Ok(Value::Object(res_obj))
}

/// Read a single child element into a `(ReadChild, is_multiple)` pair so the caller
/// does not repeat the metadata lookup when inserting into the parent object.
#[allow(clippy::too_many_arguments)]
fn read_element(
    table: &'static [ElementMeta],
    reader: &mut quick_xml::NsReader<&[u8]>,
    parent_context: &str,
    (start, (name, xhtml)): (&quick_xml::events::BytesStart, (&str, bool)),
    is_empty: bool,
    depth: usize,
    version: XmlVersion,
    require_ns: bool,
) -> Result<(ReadChild, bool), XmlError> {
    if depth > MAX_DEPTH {
        return Err(XmlError::TooDeep { limit: MAX_DEPTH });
    }
    let tag = start.name().into_inner();
    if xhtml {
        let div = narrative::read(reader, start, is_empty)?;
        let value = Some(Value::String(div));
        return Ok((ReadChild::Primitive(PrimItem { value, ext: None }), false));
    }
    let scope = if is_extension(name) {
        AttrScope::Extension
    } else {
        AttrScope::Element
    };
    let attrs = read_attrs(reader, start, version, scope)?;
    let path = format!("{parent_context}.{name}");
    let meta = element_meta(table, &path, parent_context, name);
    let multiple = meta.is_some_and(ElementMeta::is_multiple);
    let type_code = meta.and_then(|el| el.chosen_type(name)).unwrap_or("");

    if type_code == "xhtml" {
        return Err(XmlError::Custom(
            "Narrative.div is not in the XHTML namespace".into(),
        ));
    }
    if type_code == "Resource" {
        if is_empty {
            return Err(XmlError::Custom(format!(
                "empty embedded resource container <{name}/>"
            )));
        }
        if attrs.id.is_some() || attrs.value.is_some() {
            return Err(XmlError::Custom(format!(
                "unexpected attribute on the resource container <{name}>"
            )));
        }
        let res = read_embedded_resource(table, reader, tag, depth + 1, version, require_ns)?;
        return Ok((ReadChild::Complex(res), multiple));
    }

    let primitive = is_primitive_type(type_code) || attrs.value.is_some();

    let mut obj = Map::new();
    if let Some(id) = attrs.id {
        obj.insert("id".to_string(), Value::String(id));
    }
    if let Some(url) = attrs.url {
        obj.insert("url".to_string(), Value::String(url));
    }
    // The child context: primitive children (extensions) live under `Element`;
    // a named datatype switches context to that type; a backbone (or unknown)
    // keeps the path.
    let child_context = if primitive {
        "Element"
    } else if is_datatype(type_code) {
        type_code
    } else {
        &path
    };
    let _has_children = !is_empty
        && read_children(
            table,
            reader,
            tag,
            child_context,
            &mut obj,
            depth + 1,
            version,
            require_ns,
        )?;
    if primitive {
        let value = attrs.value.map(|v| coerce(&v, type_code));
        let ext = (!obj.is_empty()).then_some(Value::Object(obj));
        return Ok((ReadChild::Primitive(PrimItem { value, ext }), multiple));
    }
    Ok((ReadChild::Complex(Value::Object(obj)), multiple))
}

/// Insert a child value into `obj`, wrapping in an array when the element is a
/// repeating (`is_multiple`) element or already present.
fn insert_child(obj: &mut Map<String, Value>, name: &str, child: Value, multiple: bool) {
    match obj.get_mut(name) {
        Some(Value::Array(arr)) => arr.push(child),
        Some(existing) => {
            let prev = existing.take();
            *existing = Value::Array(vec![prev, child]);
        }
        None => {
            if multiple {
                obj.insert(name.to_string(), Value::Array(vec![child]));
            } else {
                obj.insert(name.to_string(), child);
            }
        }
    }
}

/// Coerce a FHIR XML `value` attribute (always a string) into the JSON type the
/// element's primitive type implies.
fn coerce(value: &str, type_code: &str) -> Value {
    if type_code == "boolean"
        && let Ok(b) = value.parse::<bool>()
    {
        return Value::Bool(b);
    }
    if is_number_type(type_code)
        && let Ok(n) = value.parse::<::serde_json::Number>()
    {
        return Value::Number(n);
    }
    Value::String(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::TypeRef;

    const EMPTY: &[&str] = &[];

    macro_rules! el {
        ($path:expr, $max:expr, $ty:expr) => {
            ElementMeta {
                path: $path,
                min: 0,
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

    // Sorted by path for binary search.
    static TABLE: &[ElementMeta] = &[
        el!("Bundle.entry", "*", "BackboneElement"),
        el!("Bundle.entry.resource", "1", "Resource"),
        el!("Element.extension", "*", "Extension"),
        el!("Extension.url", "1", "uri"),
        el!("Extension.valueString", "1", "string"),
        el!("HumanName.given", "*", "string"),
        el!("Narrative.div", "1", "xhtml"),
        el!("Patient.active", "1", "boolean"),
        el!("Patient.birthDate", "1", "date"),
        el!("Patient.contained", "*", "Resource"),
        el!("Patient.count", "1", "integer"),
        el!("Patient.id", "1", "id"),
        el!("Patient.name", "*", "HumanName"),
        el!("Patient.text", "1", "Narrative"),
    ];

    /// XML 1.0 has no way to hold most control characters: not as themselves
    /// and not as a reference. A document with one is not XML (audit
    /// 2026-12-31, finding 24).
    #[test]
    fn characters_xml_forbids_are_refused_on_both_sides() {
        for bad in [
            '\u{0}', '\u{1}', '\u{8}', '\u{b}', '\u{1f}', '\u{fffe}', '\u{ffff}',
        ] {
            let text = format!("Secret{bad}");
            for doc in [
                ::serde_json::json!({ "resourceType": "Patient", "birthDate": text }),
                ::serde_json::json!({ "resourceType": "Patient", "name": [{ "given": [text] }] }),
                ::serde_json::json!({ "resourceType": "Patient", "name": [{ "id": text }] }),
                ::serde_json::json!({
                    "resourceType": "Patient",
                    "extension": [{ "url": text, "valueString": "x" }]
                }),
            ] {
                let error = try_to_xml(&doc, "Patient").expect_err("not XML");
                assert!(!format!("{error}").contains("Secret"), "{error}");
                // The writer that cannot fail still writes a document.
                let written = to_xml(&doc, "Patient");
                assert!(!written.contains(bad), "{written:?}");
                xml_to_value(TABLE, &written).expect("well-formed");
            }
            let raw = format!(r#"<Patient><birthDate value="{bad}"/></Patient>"#);
            assert!(xml_to_value(TABLE, &raw).is_err(), "{raw:?}");
            let referenced = format!(
                r#"<Patient><birthDate value="Secret&#{};"/></Patient>"#,
                u32::from(bad)
            );
            let error = xml_to_value(TABLE, &referenced).expect_err("not XML");
            assert!(!format!("{error}").contains("Secret"), "{error}");
        }
        // The three control characters XML does allow survive.
        let doc = ::serde_json::json!({ "resourceType": "Patient", "birthDate": "a\tb\nc\rd" });
        let written = try_to_xml(&doc, "Patient").expect("XML");
        assert_eq!(xml_to_value(TABLE, &written).unwrap(), doc);
    }

    /// Only an extension has a `url` attribute. Elsewhere the reader used to
    /// accept it and the value was lost when the resource was built (audit
    /// 2026-12-31, finding 25).
    #[test]
    fn a_url_attribute_is_accepted_on_extensions_only() {
        for xml in [
            r#"<Patient><active url="urn:x" value="true"/></Patient>"#,
            r#"<Patient><name url="urn:x"><given value="A"/></name></Patient>"#,
            r#"<Patient><name><given url="urn:x" value="A"/></name></Patient>"#,
            r#"<Patient><text url="urn:x"/></Patient>"#,
            r#"<Patient><unknown url="urn:x"/></Patient>"#,
            r#"<Bundle><entry><resource url="urn:x"><Patient/></resource></entry></Bundle>"#,
            r#"<Bundle><entry><resource id="a"><Patient/></resource></entry></Bundle>"#,
            r#"<Bundle><entry><resource value="a"><Patient/></resource></entry></Bundle>"#,
        ] {
            assert!(xml_to_value(TABLE, xml).is_err(), "{xml}");
        }
        for name in ["extension", "modifierExtension"] {
            let xml = format!(r#"<Patient><{name} url="urn:x"/></Patient>"#);
            let read = xml_to_value(TABLE, &xml).expect(&xml);
            let member = &read[name];
            let first = member.as_array().map_or(member, |items| &items[0]);
            assert_eq!(first["url"], "urn:x", "{xml}");
        }
    }

    /// A prefix is spelling. These three documents say the same thing, and an
    /// explicit `false` must survive each of them.
    #[test]
    fn a_namespace_prefix_does_not_change_what_a_document_says() {
        let want = ::serde_json::json!({
            "resourceType": "Patient",
            "active": false,
            "contained": [{"resourceType": "Patient", "active": true}]
        });
        for xml in [
            r#"<Patient xmlns="http://hl7.org/fhir"><active value="false"/>
               <contained><Patient><active value="true"/></Patient></contained></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:f="http://hl7.org/fhir"><f:active value="false"/>
               <f:contained><f:Patient><f:active value="true"/></f:Patient></f:contained></Patient>"#,
            r#"<f:Patient xmlns:f="http://hl7.org/fhir"><f:active value="false"></f:active>
               <f:contained><f:Patient><f:active value="true"/></f:Patient></f:contained></f:Patient>"#,
            r#"<Patient><x:active xmlns:x="http://hl7.org/fhir" value="false"/>
               <contained><Patient><active value="true"/></Patient></contained></Patient>"#,
        ] {
            assert_eq!(xml_to_value(TABLE, xml).unwrap(), want, "{xml}");
        }
    }

    #[test]
    fn elements_from_other_namespaces_are_refused_not_dropped() {
        for xml in [
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:o="urn:other"><o:active value="false"/></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><active xmlns="urn:other" value="false"/></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><p:active value="false"/></Patient>"#,
            r#"<Patient xmlns="urn:other"><active value="false"/></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:h="http://www.w3.org/1999/xhtml"><h:active value="false"/></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><active xmlns="" value="false"/></Patient>"#,
            r#"<f:Patient xmlns:f="http://hl7.org/fhir"><active value="false"/></f:Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><div xmlns="http://www.w3.org/1999/xhtml"><p>x</p></div></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><text><p xmlns="http://www.w3.org/1999/xhtml">x</p></text></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><active foo="false" value="false"/></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:f="http://hl7.org/fhir"><active f:value="false"/></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xsi:schemaLocation="urn:x"/>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:xsi="urn:not-xsi" xsi:schemaLocation="urn:x"/>"#,
            r#"<Patient xmlns="http://hl7.org/fhir"><contained><Patient id="c1"/></contained></Patient>"#,
        ] {
            assert!(xml_to_value(TABLE, xml).is_err(), "{xml}");
        }
        for xml in [
            r#"<Patient xmlns="http://hl7.org/fhir"><text><div xmlns="http://www.w3.org/1999/xhtml"><p><b>x</b></p></div></text></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:h="http://www.w3.org/1999/xhtml"><text><h:div><h:p>x</h:p></h:div></text></Patient>"#,
            r#"<Patient xmlns="http://hl7.org/fhir" xmlns:s="http://www.w3.org/2001/XMLSchema-instance" s:schemaLocation="urn:x"><text><div xmlns="http://www.w3.org/1999/xhtml" class="narrative"><p xml:lang="en"><b>x</b></p></div></text><active value="false"/></Patient>"#,
        ] {
            assert!(xml_to_value(TABLE, xml).is_ok(), "{xml}");
        }
    }

    #[test]
    fn xml_round_trips_primitives_extensions_arrays_and_embedded_resources() {
        let doc = ::serde_json::json!({
            "resourceType": "Bundle",
            "entry": [{
                "resource": {
                    "resourceType": "Patient",
                    "id": "p1",
                    "active": true,
                    "count": 3,
                    "birthDate": "1980-01-01",
                    "_birthDate": {
                        "id": "bd1",
                        "extension": [{"url": "https://example.org/e", "valueString": "approx"}]
                    },
                    "_active": {"id": "a1"},
                    "name": [{
                        "id": "n1",
                        "given": ["Alice", null, "Carol"],
                        "_given": [
                            null,
                            {"extension": [{"url": "https://example.org/m", "valueString": "masked"}]},
                            {"id": "g3"}
                        ]
                    }],
                    "contained": [{
                        "resourceType": "Patient",
                        "id": "c1",
                        "active": false
                    }]
                }
            }]
        });
        let xml = to_xml(&doc, "Bundle");
        assert!(xml.contains("xmlns=\"http://hl7.org/fhir\""));
        assert!(xml.contains("<resource><Patient>"));
        assert!(xml.contains("<contained><Patient>"));
        assert!(xml.contains("<birthDate id=\"bd1\" value=\"1980-01-01\">"));

        let parsed = xml_to_value(TABLE, &xml).expect("parse xml");
        assert_eq!(parsed, doc);

        // Also exercise extension-only singular & repeating `_field` without base key,
        // `from_xml`, empty complex elements, null entries, comments/PIs, and non-empty / empty self-closing roots.
        let ext_only = ::serde_json::json!({
            "resourceType": "Patient",
            "_birthDate": {"id": "only-id"},
            "name": [{"_given": [{"id": "g-only"}]}]
        });
        let ext_xml = to_xml(&ext_only, "Patient");
        let ext_back: Value = from_xml(TABLE, &ext_xml).expect("from_xml");
        assert_eq!(ext_back, ext_only);

        let empty_and_nulls = ::serde_json::json!({
            "resourceType": "Patient",
            "id": null,
            "name": [{
                "given": [null, "Ada"],
                "_given": [null, {"extension": [{"url": "http://ex", "valueString": "ok"}]}]
            }],
            "emptyComplex": {}
        });
        let en_xml = to_xml(&empty_and_nulls, "Patient");
        assert!(en_xml.contains("<emptyComplex/>"));
        assert!(scalar_str(&Value::Null).is_none());

        let empty_root = xml_to_value(
            TABLE,
            "<?xml version='1.0'?><!-- c --><Patient/>  <!-- tail --><?pi ok?>  ",
        )
        .unwrap();
        assert_eq!(empty_root, ::serde_json::json!({"resourceType": "Patient"}));

        let with_comments = xml_to_value(
            TABLE,
            "<Bundle><entry><!-- inner --><resource>  <!-- before --><Patient/>  <!-- after --></resource></entry></Bundle>",
        )
        .expect("comments inside complex and embedded resource");
        assert_eq!(
            with_comments["entry"][0]["resource"]["resourceType"],
            "Patient"
        );

        // Exercise write_primitive_pair with `(Some(Array), None)` directly, plus multi-child ext.
        let mut buf = String::new();
        write_primitive_pair(
            &mut buf,
            "given",
            Some(&::serde_json::json!(["A", null, "B"])),
            None,
            &Order::Leaf,
        );
        assert!(buf.contains("<given value=\"A\"/>"));
        let multi_ext = ::serde_json::json!({
            "resourceType": "Patient",
            "birthDate": "1980-01-01",
            "_birthDate": {
                "extension": [{"url": "http://ex/1", "valueString": "a"}],
                "extra": "b"
            }
        });
        assert!(to_xml(&multi_ext, "Patient").contains("<extra value=\"b\"/>"));

        // Repeating unknown elements merge into an array via `insert_child` (including 3rd push).
        let unknown_rep =
            xml_to_value(TABLE, "<Patient><x/><x/><x/></Patient>").expect("unknown repeat");
        assert_eq!(unknown_rep["x"].as_array().unwrap().len(), 3);

        // Repeating primitive with extensions exercises `_name` array emission.
        let rep_prim_ext = xml_to_value(
            TABLE,
            "<Patient><name><given value='A'><extension url='http://ex'><valueString value='1'/></extension></given><given value='B'/></name></Patient>",
        )
        .expect("repeating prim ext");
        assert_eq!(
            rep_prim_ext["name"][0]["_given"].as_array().unwrap().len(),
            2
        );
    }

    #[test]
    fn xml_rejects_malformed_doctype_trailing_empty_resource_and_deep_nesting() {
        for bad in [
            "<!DOCTYPE foo><Patient/>",
            "text<Patient/>",
            "&amp;<Patient/>",
            "",
            "</Patient>",
            "<Patient/><extra/>",
            "<Patient><active value='true'>",
            "<Bundle><entry><resource/></entry></Bundle>",
            "<Bundle><entry><resource></resource></entry></Bundle>",
            "<Bundle><entry><resource>text</resource></entry></Bundle>",
            "<Bundle><entry><resource>",
            "<Bundle><entry><resource><Patient/>",
            "<Bundle><entry><resource><Patient/></resource>",
            "<Bundle><entry><resource><Patient/><Patient/></resource></entry></Bundle>",
            "<Bundle><entry><resource><Patient>",
        ] {
            let err = xml_to_value(TABLE, bad).expect_err(bad);
            assert!(!err.to_string().is_empty(), "{bad}");
        }

        // Depth limit exceeded in both read_children and read_embedded_resource.
        let mut deep = String::from("<Patient>");
        for _ in 0..=MAX_DEPTH + 2 {
            deep.push_str("<name>");
        }
        for _ in 0..=MAX_DEPTH + 2 {
            deep.push_str("</name>");
        }
        deep.push_str("</Patient>");
        let err = xml_to_value(TABLE, &deep).unwrap_err();
        assert!(matches!(err, XmlError::TooDeep { limit: MAX_DEPTH }));
        assert!(err.to_string().contains("128"));

        let mut deep_emb = String::from("<Bundle>");
        for _ in 0..=MAX_DEPTH {
            deep_emb.push_str("<entry><resource><Bundle>");
        }
        let err_emb = xml_to_value(TABLE, &deep_emb).unwrap_err();
        assert!(matches!(err_emb, XmlError::TooDeep { limit: MAX_DEPTH }));

        // Direct `read_children` depth-limit check.
        let mut r = quick_xml::NsReader::from_str("</Patient>");
        let mut m = Map::new();
        assert!(matches!(
            read_children(
                TABLE,
                &mut r,
                "Patient",
                "Patient",
                &mut m,
                MAX_DEPTH + 1,
                quick_xml::XmlVersion::Implicit1_0,
                false,
            ),
            Err(XmlError::TooDeep { limit: MAX_DEPTH })
        ));

        // Deserialize error & XmlError::Xml display.
        let bad_deser: Result<u32, _> = from_xml(TABLE, "<Patient/>");
        assert!(matches!(bad_deser, Err(XmlError::Deserialize(_))));
        assert!(!bad_deser.unwrap_err().to_string().is_empty());

        let bad_attr = xml_to_value(TABLE, "<Patient id='1' id='2'/>").unwrap_err();
        assert!(matches!(bad_attr, XmlError::Xml(_)));
        assert!(bad_attr.to_string().contains("XML error"));
    }
}
