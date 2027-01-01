//! `Narrative.div`: the one element of a FHIR® resource that is XHTML.
//!
//! JSON holds it as a string, XML as the element itself (R6.17). The markup is
//! copied, never rebuilt, so attributes, references, comments, CDATA sections
//! and white space survive as written. It is checked while it is copied: the
//! string goes into a document unescaped, so one that is not a single
//! well-formed `<div>` could otherwise close the narrative and add elements to
//! the resource.
//!
//! Only the markup is checked, not what it does. A script or an event handler
//! is kept, so sanitize a narrative before displaying it.

use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace, PrefixDeclaration, ResolveResult};
use quick_xml::{NsReader, XmlVersion};

use super::{MAX_DEPTH, XHTML_NS, XmlError};

fn refuse<T>(why: &str) -> Result<T, XmlError> {
    Err(XmlError::Custom(format!("Narrative.div {why}")))
}

/// Read the rest of the `<div>` whose tag is `start`, returning it as the
/// string JSON holds.
pub(super) fn read(
    reader: &mut NsReader<&[u8]>,
    start: &BytesStart,
    is_empty: bool,
) -> Result<String, XmlError> {
    let config = reader.config().clone();
    // White space is content here, and `--` in a comment is not well-formed.
    reader.config_mut().trim_text(false);
    reader.config_mut().check_comments = true;
    let copied = copy(reader, start, is_empty);
    *reader.config_mut() = config;
    let copied = copied?;
    if copied.prefixed {
        // The prefix may be declared outside the narrative, which the string
        // does not carry.
        parse(&copied.div)?;
    }
    Ok(copied.div)
}

/// The markup to write for the string `div`, or why it cannot be written.
///
/// This is `div` itself when it is a `<div>` in the XHTML namespace. One that
/// declares no namespace is given the XHTML one.
pub(super) fn checked(div: &str) -> Result<String, XmlError> {
    parse(div).map(|copied| copied.div)
}

/// Write the string `div`. One that is not a well-formed `<div>` is written as
/// the text of one, which keeps its content and cannot alter the document.
pub(super) fn write(out: &mut String, div: &str) {
    if let Ok(markup) = checked(div) {
        out.push_str(&markup);
        return;
    }
    let text: String = div
        .chars()
        .map(|c| if is_xml_char(c) { c } else { '\u{FFFD}' })
        .collect();
    out.push_str("<div");
    super::write_attribute(out, "xmlns", XHTML_NS);
    out.push('>');
    out.push_str(&quick_xml::escape::escape(text.as_str()));
    out.push_str("</div>");
}

/// A narrative's markup, and whether an attribute in it uses a prefix.
struct Copied {
    div: String,
    prefixed: bool,
}

/// Parse a string holding one `<div>` and nothing else.
fn parse(div: &str) -> Result<Copied, XmlError> {
    let mut reader = NsReader::from_str(div);
    reader.config_mut().check_comments = true;
    reader
        .resolver_mut()
        .add(PrefixDeclaration::Default, Namespace(XHTML_NS))
        .map_err(quick_xml::Error::from)?;
    let mut copied = None;
    loop {
        match reader.read_event()? {
            Event::Start(start) if copied.is_none() => {
                copied = Some(copy(&mut reader, &start, false)?);
            }
            Event::Empty(start) if copied.is_none() => {
                copied = Some(copy(&mut reader, &start, true)?);
            }
            Event::Text(text) if is_white_space(&text) => {}
            Event::Eof => break,
            _ => return refuse("holds something other than one <div>"),
        }
    }
    copied.map_or_else(|| refuse("holds no <div>"), Ok)
}

/// Copy the element that `start` opens, up to and including its end tag.
///
/// This is a loop and not a recursion. The nesting is still bounded, for the
/// sake of whatever parses the string next.
fn copy(
    reader: &mut NsReader<&[u8]>,
    start: &BytesStart,
    is_empty: bool,
) -> Result<Copied, XmlError> {
    if start.local_name().into_inner() != "div" {
        return refuse("is not a <div>");
    }
    let mut copied = Copied {
        div: String::new(),
        prefixed: false,
    };
    copy_tag(reader, start, is_empty, true, &mut copied)?;
    let mut open = usize::from(!is_empty);
    while open > 0 {
        let rest: &[u8] = reader.get_ref();
        let event = reader.read_event()?;
        let len = rest.len() - reader.get_ref().len();
        match event {
            Event::Start(_) | Event::Empty(_) if open >= MAX_DEPTH => {
                return Err(XmlError::TooDeep { limit: MAX_DEPTH });
            }
            Event::Start(tag) => {
                copy_tag(reader, &tag, false, false, &mut copied)?;
                open += 1;
            }
            Event::Empty(tag) => copy_tag(reader, &tag, true, false, &mut copied)?,
            Event::End(tag) if tag.name().prefix().is_none() => {
                copy_raw(rest, len, &mut copied)?;
                open -= 1;
            }
            Event::End(tag) => {
                copied.div.push_str("</");
                copied.div.push_str(tag.local_name().into_inner());
                copied.div.push('>');
                open -= 1;
            }
            Event::GeneralRef(reference) => {
                let known = match reference.resolve_char_ref()? {
                    Some(c) => is_xml_char(c),
                    None => {
                        // Not `resolve_predefined_entity`: another crate can add
                        // HTML's entities to that through a Cargo feature.
                        resolve_xml_entity(reference.as_ref()).is_some()
                    }
                };
                if !known {
                    return refuse("uses a reference XML does not define");
                }
                copy_raw(rest, len, &mut copied)?;
            }
            Event::Text(text) if text.contains("]]>") => {
                return refuse("holds `]]>` outside a CDATA section");
            }
            Event::Text(_) | Event::CData(_) | Event::Comment(_) => {
                copy_raw(rest, len, &mut copied)?;
            }
            Event::PI(_) | Event::Decl(_) | Event::DocType(_) => {
                return refuse("holds a processing instruction or a declaration");
            }
            Event::Eof => return refuse("is not closed"),
        }
    }
    Ok(copied)
}

/// Copy the first `len` bytes of `rest` as they are.
fn copy_raw(rest: &[u8], len: usize, copied: &mut Copied) -> Result<(), XmlError> {
    let Some(raw) = rest
        .get(..len)
        .and_then(|raw| std::str::from_utf8(raw).ok())
    else {
        return refuse("is not UTF-8");
    };
    if !raw.chars().all(is_xml_char) {
        return refuse("holds a character XML does not allow");
    }
    copied.div.push_str(raw);
    Ok(())
}

/// Copy a start tag, or an empty-element tag. An element's prefix is dropped,
/// since JSON expects a plain `<div>` and the prefix may be declared outside
/// it. `root` is given the XHTML namespace if it does not declare it.
fn copy_tag(
    reader: &NsReader<&[u8]>,
    tag: &BytesStart,
    is_empty: bool,
    root: bool,
    copied: &mut Copied,
) -> Result<(), XmlError> {
    let (namespace, name) = reader.resolver().resolve_element(tag.name());
    if namespace != ResolveResult::Bound(Namespace(XHTML_NS)) {
        return refuse("holds an element outside the XHTML namespace");
    }
    let name = name.into_inner();
    if !is_name(name) {
        return refuse("holds a malformed tag");
    }
    let mut declared = false;
    for attribute in tag.attributes() {
        let attribute = attribute.map_err(quick_xml::Error::from)?;
        let Ok(value) =
            attribute.normalized_value_with(XmlVersion::Implicit1_0, 1, resolve_xml_entity)
        else {
            return refuse("uses a reference XML does not define");
        };
        if !is_name(attribute.key.as_ref())
            || attribute.value.contains('<')
            || !attribute.value.chars().all(is_xml_char)
            || !value.chars().all(is_xml_char)
        {
            return refuse("holds a malformed attribute");
        }
        if attribute.key.as_ref() == "xmlns" {
            if value != XHTML_NS {
                return refuse("declares a default namespace other than XHTML");
            }
            declared = true;
        } else if has_foreign_prefix(reader, &attribute)? {
            copied.prefixed = true;
        }
    }
    copied.div.push('<');
    copied.div.push_str(name);
    if root && !declared {
        super::write_attribute(&mut copied.div, "xmlns", XHTML_NS);
    }
    copied.div.push_str(tag.attributes_raw());
    copied.div.push_str(if is_empty { "/>" } else { ">" });
    Ok(())
}

/// Whether the attribute has a prefix that a document must declare. One that
/// is not declared is an error.
fn has_foreign_prefix(reader: &NsReader<&[u8]>, attribute: &Attribute) -> Result<bool, XmlError> {
    let Some(prefix) = attribute.key.prefix() else {
        return Ok(false);
    };
    if prefix.is_xml() || prefix.is_xmlns() {
        return Ok(false);
    }
    match reader.resolver().resolve_attribute(attribute.key).0 {
        ResolveResult::Bound(_) => Ok(true),
        _ => refuse("uses an attribute prefix it does not declare"),
    }
}

/// Whether `text` is only the white space XML allows between elements.
pub(super) fn is_white_space(text: &str) -> bool {
    text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

/// XML 1.0's `Char`. A `char` is never a surrogate.
pub(super) fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'..)
}

/// Whether `name` is safe as an XML name: no ASCII but letters, digits and
/// `_ : - .`, the last two and digits not leading.
fn is_name(name: &str) -> bool {
    let start = |c: char| c.is_ascii_alphabetic() || c == '_' || c == ':' || !c.is_ascii();
    name.starts_with(start)
        && name
            .chars()
            .all(|c| start(c) || c.is_ascii_digit() || matches!(c, '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPEN: &str = r#"<div xmlns="http://www.w3.org/1999/xhtml">"#;

    fn div(inner: &str) -> String {
        format!("{OPEN}{inner}</div>")
    }

    /// Read `xml`, whose root element is the narrative.
    fn read_root(xml: &str) -> Result<String, XmlError> {
        let mut reader = NsReader::from_str(xml);
        reader.config_mut().trim_text(true);
        loop {
            match reader.read_event()? {
                Event::Start(start) => return read(&mut reader, &start, false),
                Event::Empty(start) => return read(&mut reader, &start, true),
                _ => {}
            }
        }
    }

    #[test]
    fn markup_is_kept_as_written_both_ways() {
        for markup in [
            div(""),
            div("  leading, <b>bold</b> <i>italic</i>\r\n\ttrailing  "),
            div("a &lt; b &amp;&amp; c &#160; &#xA0; &quot;&apos;&gt;"),
            div("<!-- a <comment> &unread; --><![CDATA[ 1 < 2 & 3 ]]>"),
            div(
                r#"<a href='x?a=1&amp;b=2'  title="it's > &#10;">x</a ><br /><br/><img src="i" alt=""/>"#,
            ),
            div(r#"<p xml:lang="en" id="p1" class="a  b">\u{e9}\u{4e2d}\u{1f600}</p>"#),
            div(r#"<p xmlns:o="urn:o" o:x="1">x</p>"#),
            r#"<div  xmlns='http://www.w3.org/1999/xhtml' />"#.to_string(),
        ] {
            assert_eq!(checked(&markup).expect(&markup), markup);
            assert_eq!(read_root(&markup).expect(&markup), markup);
            assert_eq!(read_root(&format!("\u{feff}{markup}")).unwrap(), markup);
        }
    }

    #[test]
    fn the_string_stands_on_its_own() {
        let want = r#"<div xmlns="http://www.w3.org/1999/xhtml" class="c"><p>x</p></div>"#;
        assert_eq!(checked(r#" <div class="c"><p>x</p></div> "#).unwrap(), want);
        let inherit = |markup: &str| {
            let xml = format!(
                r#"<r xmlns:h="http://www.w3.org/1999/xhtml" xmlns:o="urn:o">{markup}</r>"#
            );
            let mut reader = NsReader::from_str(&xml);
            reader.read_event().unwrap();
            let Event::Start(start) = reader.read_event().unwrap() else {
                panic!("no start tag");
            };
            read(&mut reader, &start, false)
        };
        assert_eq!(
            inherit(r#"<h:div class="c"><h:p>x</h:p></h:div>"#).unwrap(),
            want
        );
        // Dropping the prefix would move these to the default namespace.
        assert!(inherit(r#"<h:div xmlns="urn:o"><h:p>x</h:p></h:div>"#).is_err());
        assert!(inherit(r#"<h:div><h:p xmlns="">x</h:p></h:div>"#).is_err());
        // `o` is declared outside the narrative, so the string would lose it.
        assert!(inherit(r#"<h:div><h:p o:x="1">x</h:p></h:div>"#).is_err());
        assert!(inherit(r#"<h:div xmlns:o="urn:o"><h:p o:x="1">x</h:p></h:div>"#).is_ok());
    }

    #[test]
    fn markup_that_is_not_one_well_formed_div_is_refused_both_ways() {
        for markup in [
            div("<p>x</div>"),
            div("&nbsp;"),
            div("&#0;"),
            div("&#1;"),
            div("a & b"),
            div("\u{1}"),
            div("]]>"),
            div("<?php echo ?>"),
            div("<!DOCTYPE div [<!ENTITY a \"b\">]>"),
            div("<!-- a -- b -->"),
            div("<p a=\"1\" a=\"2\"/>"),
            div("<p a=1/>"),
            div("<p a/>"),
            div("<p a=\"<\"/>"),
            div("<p a=\"&nbsp;\"/>"),
            div("<p a=\"&#1;\"/>"),
            div("<p<b/>"),
            div("<p a<b=\"1\"/>"),
            div("<o:p/>"),
            div("<p o:x=\"1\"/>"),
            div("<p xmlns=\"http://hl7.org/fhir\"/>"),
            div("<p xmlns=\"\"/>"),
            div("<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            OPEN.to_string(),
            format!("{OPEN}<p>x</p>"),
            format!("{OPEN}x"),
            r#"<p xmlns="http://www.w3.org/1999/xhtml">x</p>"#.to_string(),
        ] {
            assert!(checked(&markup).is_err(), "written: {markup}");
            assert!(read_root(&markup).is_err(), "read: {markup}");
        }
        // These are a string's problem only: a document has no such place.
        for text in [
            "".to_string(),
            "text".to_string(),
            div("x") + "y",
            div("x") + &div("y"),
            format!("<!-- c -->{}", div("x")),
            format!("<!DOCTYPE div>{}", div("x")),
            format!("<?xml version=\"1.0\"?>{}", div("x")),
            div("x</div></text><active value=\"false\"/><text><div>"),
        ] {
            assert!(checked(&text).is_err(), "written: {text}");
        }
    }

    #[test]
    fn nesting_is_bounded() {
        let nested = |n: usize| div(&format!("{}{}", "<b>".repeat(n), "</b>".repeat(n)));
        assert!(checked(&nested(MAX_DEPTH - 1)).is_ok());
        for markup in [nested(MAX_DEPTH), nested(200_000)] {
            for result in [checked(&markup), read_root(&markup)] {
                assert!(matches!(
                    result,
                    Err(XmlError::TooDeep { limit: MAX_DEPTH })
                ));
            }
        }
    }

    #[test]
    fn a_string_that_is_no_div_is_written_as_text() {
        let mut out = String::new();
        write(&mut out, "</div><x a=\"&nbsp;\">\u{1}");
        assert_eq!(
            out,
            div("&lt;/div&gt;&lt;x a=&quot;&amp;nbsp;&quot;&gt;\u{FFFD}")
        );
        assert!(checked(&out).is_ok());
    }

    /// An error must not repeat what the narrative says (it is PHI).
    #[test]
    fn errors_do_not_quote_the_narrative() {
        for markup in [
            div("Secret &nbsp;"),
            div("Secret ]]>"),
            div("<p a=\"&Secret;\"/>"),
            div("<svg xmlns=\"urn:Secret\"/>"),
            div("<p Secret:x=\"1\"/>"),
            "Secret".to_string(),
        ] {
            let error = checked(&markup).unwrap_err();
            assert!(!format!("{error} {error:?}").contains("Secret"), "{error}");
        }
    }
}
