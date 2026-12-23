//! `Narrative.div` in XML (model R6.17), and text outside it (R6.16).

#![cfg(feature = "xml")]

/// Published resources go to XML and back, and each narrative is the string it
/// was. No release's examples are fetched as XML, so the XML is this crate's
/// own, read by `quick_xml` as well as by this crate.
macro_rules! release_test {
    ($module:ident, $feature:literal, $minimum:expr, $unwritable:expr, $files:expr) => {
        #[cfg(feature = $feature)]
        mod $module {
            use fhir::$module::{resources::Resource, xml};
            use serde_json::Value;

            #[test]
            fn published_narratives_round_trip() {
                crate::common::with_large_stack(|| {
                    let mut narratives = 0;
                    let mut rejected = 0;
                    let mut unwritable = 0;
                    let mut failures = Vec::new();
                    let mut undeclared = 0;
                    for mut json in super::resources($files) {
                        let original = serde_json::from_value::<Resource>(json.clone());
                        // Compared with what is read back.
                        undeclared += super::as_xml_holds_it(&mut json);
                        let mut divs = Vec::new();
                        super::divs(&json, &mut divs);
                        // Some examples break their own release's rules; the
                        // JSON corpus tests count those.
                        let (Ok(original), Ok(want)) =
                            (original, serde_json::from_value::<Resource>(json.clone()))
                        else {
                            rejected += 1;
                            continue;
                        };
                        let name = json["resourceType"].as_str().unwrap();
                        let id = json["id"].as_str().unwrap_or_default();
                        let xml = match xml::try_to_xml(&original, name) {
                            Ok(xml) => xml,
                            Err(e) if e.to_string().contains("a reference XML does not define") => {
                                unwritable += 1;
                                continue;
                            }
                            Err(e) => {
                                failures.push(format!("{name}/{id} not written: {e}"));
                                continue;
                            }
                        };
                        assert_eq!(
                            super::tags_named_div(&xml),
                            super::tags_named_div(&divs.concat())
                        );
                        match xml::from_xml::<Resource>(&xml) {
                            Ok(back) if back == want => narratives += divs.len(),
                            Ok(back) => {
                                let mut diffs = Vec::new();
                                let back: Value = serde_json::to_value(back).unwrap();
                                crate::common::diff_json("", &json, &back, &mut diffs);
                                failures.push(format!("{name}/{id} changed: {diffs:?}"));
                            }
                            Err(e) => failures.push(format!("{name}/{id} not read: {e}")),
                        }
                    }
                    println!(
                        "{narratives} narratives read, {undeclared} narratives found without \
                         a namespace, {rejected} resources rejected as JSON"
                    );
                    assert!(
                        failures.is_empty(),
                        "{} failures:\n{}",
                        failures.len(),
                        failures[..failures.len().min(20)].join("\n")
                    );
                    assert_eq!(unwritable, $unwritable, "resources using HTML's entities");
                    assert!(narratives >= $minimum, "only {narratives} narratives");
                });
            }
        }
    };
}

// The minimum is what the committed files hold; the fetched examples add more.
// Some of DSTU2's definitions use `&nbsp;` and `&copy;`, which XML does not
// define, so those cannot be written.
release_test!(r2, "r2", 40, 128, &["r2/fhir-definitions-json"]);
release_test!(
    r3,
    "r3",
    40,
    0,
    &["r3/fhir-examples-json", "roundtrip_examples_r3"]
);
release_test!(
    r4,
    "r4",
    40,
    0,
    &["r4/fhir-examples-json", "roundtrip_examples_r4"]
);
release_test!(
    r4b,
    "r4b",
    40,
    0,
    &["r4b/fhir-examples-json", "roundtrip_examples_r4b"]
);
release_test!(
    r5,
    "r5",
    40,
    0,
    &["r5/fhir-examples-json", "roundtrip_examples_r5"]
);
release_test!(r6, "r6", 40, 0, &["r6/fhir-definitions-json"]);

/// The resources in these directories. A definitions file is one Bundle of
/// thousands, so its entries are taken one at a time.
fn resources(dirs: &[&str]) -> impl Iterator<Item = serde_json::Value> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let files: Vec<_> = dirs
        .iter()
        .flat_map(|dir| {
            let base = if dir.contains('/') {
                "doc/fhir-specifications"
            } else {
                "tests/data"
            };
            crate::common::json_files(&root.join(base).join(dir))
        })
        .collect();
    files.into_iter().flat_map(|file| {
        let definitions = file.to_string_lossy().contains("fhir-definitions-json");
        let text = std::fs::read_to_string(&file).expect("example");
        let mut json: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        let found = if definitions && json["resourceType"] == "Bundle" {
            json["entry"]
                .as_array_mut()
                .map(std::mem::take)
                .unwrap_or_default()
                .into_iter()
                .map(|mut entry| entry["resource"].take())
                .collect()
        } else {
            vec![json]
        };
        found.into_iter().filter(|r| r["resourceType"].is_string())
    })
}

/// Make `value` what XML can hold: declare the namespace on every narrative that
/// is a bare `<div>`, as many of DSTU2's definitions are, and drop what is
/// nothing in the model or in XML: DSTU2's `fhir_comments`, a `_` sibling with
/// nothing else in it, and an array of nulls, which only marks places in its
/// sibling. Returns the number of narratives changed.
fn as_xml_holds_it(value: &mut serde_json::Value) -> usize {
    use serde_json::Value;
    let mut count = 0;
    match value {
        Value::Array(items) => {
            for item in items {
                count += as_xml_holds_it(item);
            }
        }
        Value::Object(members) => {
            members.remove("fhir_comments");
            for (key, child) in members.iter_mut() {
                if let (Value::String(div), "div") = (&mut *child, key.as_str()) {
                    if let Some(rest) = div.strip_prefix("<div>") {
                        *div = format!("<div xmlns=\"http://www.w3.org/1999/xhtml\">{rest}");
                        count += 1;
                    }
                } else {
                    count += as_xml_holds_it(child);
                }
            }
            members.retain(|key, child| match child {
                Value::Array(items) => items.is_empty() || !items.iter().all(Value::is_null),
                Value::Object(sibling) => !key.starts_with('_') || !sibling.is_empty(),
                _ => true,
            });
        }
        _ => {}
    }
    count
}

/// Every narrative's markup in `value`.
fn divs(value: &serde_json::Value, found: &mut Vec<String>) {
    use serde_json::Value;
    match value {
        Value::Array(items) => items.iter().for_each(|v| divs(v, found)),
        Value::Object(members) => {
            for (key, child) in members {
                match child {
                    Value::String(div) if key == "div" => found.push(div.clone()),
                    _ => divs(child, found),
                }
            }
        }
        _ => {}
    }
}

/// The number of XHTML `<div>` tags, read without this crate.
fn tags_named_div(xml: &str) -> usize {
    use quick_xml::events::Event;
    use quick_xml::name::{Namespace, ResolveResult};
    let mut reader = quick_xml::NsReader::from_str(xml);
    let mut count = 0;
    loop {
        match reader.read_event().expect("well-formed XML") {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "div" => {
                let (namespace, _) = reader.resolver().resolve_element(e.name());
                let xhtml = Namespace("http://www.w3.org/1999/xhtml");
                assert_eq!(namespace, ResolveResult::Bound(xhtml));
                count += 1;
            }
            Event::Eof => return count,
            _ => {}
        }
    }
}

/// The writer knows a narrative by the name `div`, so no other element may
/// have it.
#[test]
fn only_a_narrative_has_an_element_named_div() {
    let tables = [
        #[cfg(feature = "r2")]
        fhir::r2::meta::elements(),
        #[cfg(feature = "r3")]
        fhir::r3::meta::elements(),
        #[cfg(feature = "r4")]
        fhir::r4::meta::elements(),
        #[cfg(feature = "r4b")]
        fhir::r4b::meta::elements(),
        #[cfg(feature = "r5")]
        fhir::r5::meta::elements(),
        #[cfg(feature = "r6")]
        fhir::r6::meta::elements(),
    ];
    for table in tables {
        let named: Vec<_> = table
            .iter()
            .filter(|e| e.path.ends_with(".div") || e.type_codes().any(|c| c == "xhtml"))
            .map(|e| e.path)
            .collect();
        assert_eq!(named, ["Narrative.div"]);
    }
}

#[cfg(feature = "r5")]
mod narratives {
    use fhir::r5::resources::Patient;
    use fhir::r5::xml::{from_xml, to_xml, try_to_xml, xml_to_value};
    use serde_json::json;

    fn patient(div: &str) -> Patient {
        serde_json::from_value(json!({
            "active": true,
            "text": {"status": "generated", "div": div}
        }))
        .unwrap()
    }

    /// Audit F-203: a typed read failed, and a write gave `<div value="…">`.
    #[test]
    fn a_narrative_is_an_xhtml_element() {
        let div = "<div xmlns=\"http://www.w3.org/1999/xhtml\">\n <p>A &amp; B&#160;\
                   <b>C</b> <!-- D --></p>\n</div>";
        let xml = to_xml(&patient(div), "Patient");
        assert_eq!(
            xml,
            format!(
                "<Patient xmlns=\"http://hl7.org/fhir\"><text><status value=\"generated\"/>\
                 {div}</text><active value=\"true\"/></Patient>"
            )
        );
        assert_eq!(from_xml::<Patient>(&xml).unwrap(), patient(div));
    }

    /// The string goes into the document unescaped, so it must not be able to
    /// leave its element.
    #[test]
    fn a_narrative_cannot_add_elements_to_the_resource() {
        let open = "<div xmlns=\"http://www.w3.org/1999/xhtml\">";
        for div in [
            "",
            "plain text",
            &format!("{open}</div></text><active value=\"false\"/><text>{open}</div>"),
            &format!("{open}</div></text><active value=\"false\"/><!--"),
            &format!("{open}&lol;</div>"),
            &format!("<!DOCTYPE div [<!ENTITY lol \"lol\">]>{open}&lol;</div>"),
            &format!("{open}<active xmlns=\"http://hl7.org/fhir\" value=\"false\"/></div>"),
            "<script xmlns=\"http://www.w3.org/1999/xhtml\"/>",
        ] {
            let resource = patient(div);
            assert!(try_to_xml(&resource, "Patient").is_err(), "{div}");
            let xml = to_xml(&resource, "Patient");
            let back = xml_to_value(&xml).unwrap_or_else(|e| panic!("{e}: {xml}"));
            assert_eq!(back["active"], true, "{xml}");
            let mut keys: Vec<_> = back.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, ["active", "resourceType", "text"], "{xml}");
        }
    }

    #[test]
    fn a_narrative_in_an_embedded_resource_is_checked_too() {
        let bundle = json!({"resourceType": "Bundle", "type": "collection", "entry": [
            {"resource": {"resourceType": "Patient", "contained": [
                {"resourceType": "Patient", "text": {"status": "empty", "div": "<div>"}}
            ]}}
        ]});
        assert!(try_to_xml(&bundle, "Bundle").is_err());
        let extended = json!({"resourceType": "Patient", "text": {
            "status": "empty", "div": "<div/>", "_div": {"id": "x"}
        }});
        assert!(try_to_xml(&extended, "Patient").is_err());
    }

    #[test]
    fn what_a_narrative_may_not_hold_is_refused() {
        let nested = "<b>".repeat(100_000);
        for inner in [
            "<div xmlns=\"http://www.w3.org/1999/xhtml\">&nbsp;</div>",
            "<div xmlns=\"http://www.w3.org/1999/xhtml\">&lol;</div>",
            "<div xmlns=\"http://www.w3.org/1999/xhtml\"><!DOCTYPE div></div>",
            "<div xmlns=\"http://www.w3.org/1999/xhtml\"><?php x ?></div>",
            "<div xmlns=\"http://www.w3.org/1999/xhtml\"><p></div>",
            "<div xmlns=\"http://www.w3.org/1999/xhtml\"><active xmlns=\"http://hl7.org/fhir\"/></div>",
            // Not in the XHTML namespace, one of them as this crate wrote it.
            "<div>x</div>",
            "<div value=\"x\"/>",
            &format!("<div xmlns=\"http://www.w3.org/1999/xhtml\">{nested}"),
        ] {
            let xml = format!(
                "<Patient xmlns=\"http://hl7.org/fhir\"><text><status value=\"empty\"/>{inner}</text></Patient>"
            );
            assert!(
                xml_to_value(&xml).is_err(),
                "{}",
                &xml[..200.min(xml.len())]
            );
        }
    }

    /// Audit F-203: `<gender>male</gender>` was read as no gender.
    #[test]
    fn text_outside_a_narrative_is_refused() {
        for inner in [
            "<gender>male</gender>",
            "<gender value=\"male\">female</gender>",
            "male",
            "<name>Ann<family value=\"x\"/></name>",
            "<name><family value=\"x\"/>Ann</name>",
            "<gender><![CDATA[male]]></gender>",
            "<gender>&#109;ale</gender>",
            "<gender>&amp;</gender>",
            "<name><!DOCTYPE x></name>",
        ] {
            let xml = format!("<Patient xmlns=\"http://hl7.org/fhir\">{inner}</Patient>");
            let error = xml_to_value(&xml).expect_err(inner).to_string();
            assert!(!error.contains("male") && !error.contains("Ann"), "{error}");
        }
        let spaced = "<Patient xmlns=\"http://hl7.org/fhir\">\r\n\t<!-- c --> <?p i?>\n\
                      <gender value=\"male\"> <!-- c --> </gender> </Patient>";
        assert_eq!(
            xml_to_value(spaced).unwrap(),
            json!({"resourceType": "Patient", "gender": "male"})
        );
    }
}
