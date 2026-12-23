//! An element that is an object in one release and a scalar in another cannot
//! cross, and the report has to say so (model R14.7, R14.11, R14.15).
//!
//! Every such element is found by comparing the generated tables of every
//! ordered pair of the enabled releases, and a document holding it is
//! converted. The shapes are worked out here from the type codes, not with
//! `fhir::meta::json_kind`, which the converter uses.

use fhir::convert::{self, LossKind};
use fhir::meta::{self, ElementMeta};
use serde_json::{Value, json};

type Table = &'static [ElementMeta];

fn releases() -> Vec<(&'static str, Table)> {
    vec![
        #[cfg(feature = "r2")]
        ("R2", fhir::r2::meta::elements()),
        #[cfg(feature = "r3")]
        ("R3", fhir::r3::meta::elements()),
        #[cfg(feature = "r4")]
        ("R4", fhir::r4::meta::elements()),
        #[cfg(feature = "r4b")]
        ("R4B", fhir::r4b::meta::elements()),
        #[cfg(feature = "r5")]
        ("R5", fhir::r5::meta::elements()),
        #[cfg(feature = "r6")]
        ("R6", fhir::r6::meta::elements()),
    ]
}

/// A value of the shape `code` has in JSON. An element without a code reuses a
/// backbone.
fn sample(code: Option<&str>) -> Value {
    match code {
        Some("boolean") => json!(true),
        Some("integer" | "decimal" | "positiveInt" | "unsignedInt") => json!(1),
        Some(code) if code.starts_with(|c: char| c.is_ascii_lowercase()) => json!("1"),
        _ => json!({"id": "1"}),
    }
}

/// The names `element` has in JSON, with the type each one selects.
fn names(element: &ElementMeta) -> Vec<(String, Option<&'static str>)> {
    let leaf = element.path.rsplit('.').next().unwrap();
    let Some(base) = leaf.strip_suffix("[x]") else {
        return vec![(leaf.to_string(), element.type_codes().next())];
    };
    element
        .type_codes()
        .map(|code| {
            let (first, rest) = code.split_at(1);
            let name = format!("{base}{}{rest}", first.to_ascii_uppercase());
            (name, Some(code))
        })
        .collect()
}

/// The type `name` selects in `element`, or `Err` if it offers no such type.
fn selected(element: &ElementMeta, name: &str) -> Result<Option<&'static str>, ()> {
    if !element.is_choice() {
        return Ok(element.type_codes().next());
    }
    names(element)
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, code)| code)
        .ok_or(())
}

fn is_resource(table: Table, name: &str) -> bool {
    !["Resource", "DomainResource"].contains(&name)
        && meta::find(table, &format!("{name}.implicitRules")).is_some()
}

/// The members leading to a value of the type or backbone `owner`, in a
/// resource that both releases have, and whether each repeats. The first is the
/// resource. A datatype is reached through a member typed as it in both.
fn members(source: Table, target: Table, owner: &str) -> Option<Vec<(&'static str, bool)>> {
    let resource = |name: &str| is_resource(source, name) && is_resource(target, name);
    let mut members = Vec::new();
    let segments: Vec<&str> = owner.split('.').collect();
    let root = segments[0];
    if root.starts_with(|c: char| c.is_ascii_lowercase()) {
        // A primitive's own `value` is not a member in JSON.
        return None;
    }
    if is_resource(source, root) {
        let any = source
            .iter()
            .find(|e| e.path.starts_with(&format!("{root}.")))?;
        members.push((any.path.split('.').next()?, false));
    } else {
        let holder = source.iter().find(|e| {
            e.path
                .split_once('.')
                .is_some_and(|(r, leaf)| !leaf.contains('.') && resource(r))
                && e.type_codes().eq([root])
                && meta::find(target, e.path).is_some_and(|t| t.type_codes().eq([root]))
        })?;
        let (name, leaf) = holder.path.split_once('.')?;
        members.push((name, false));
        members.push((leaf, holder.is_multiple()));
    }
    for depth in 1..segments.len() {
        let element = meta::find(source, &segments[..=depth].join("."))?;
        let leaf = element.path.rsplit('.').next()?;
        members.push((leaf, element.is_multiple()));
    }
    Some(members)
}

#[test]
fn no_change_between_an_object_and_a_scalar_goes_unreported() {
    let releases = releases();
    let mut silent = Vec::new();
    let mut found = Vec::new();
    for (from, source) in &releases {
        for (to, target) in &releases {
            for element in *source {
                let Some((owner, _)) = element.path.rsplit_once('.') else {
                    continue;
                };
                for (name, code) in names(element) {
                    let path = format!("{owner}.{name}");
                    let Some(there) = meta::resolve(target, &path, owner, &name) else {
                        continue;
                    };
                    let value = sample(code);
                    let same = selected(there, &name)
                        .map(|code| std::mem::discriminant(&sample(code)))
                        .is_ok_and(|kind| kind == std::mem::discriminant(&value));
                    // A choice that lacks the type is another kind of loss.
                    if same || selected(there, &name).is_err() {
                        continue;
                    }
                    let Some(members) = members(source, target, owner) else {
                        continue;
                    };
                    let wrap = |v: Value, repeats| if repeats { json!([v]) } else { v };
                    let mut input = json!({ &name: wrap(value, element.is_multiple()) });
                    for (member, repeats) in members[1..].iter().rev() {
                        input = json!({ *member: wrap(input, *repeats) });
                    }
                    input["resourceType"] = json!(members[0].0);
                    let out = convert::resource(source, target, &input);
                    let mut full: String = members.iter().map(|(m, _)| format!("{m}.")).collect();
                    full.push_str(&name);
                    // Reported here, or lost with an element that holds it.
                    let reported = out.report.iter().any(|loss| {
                        let path = loss.path.replace("[0]", "");
                        loss.kind.discards_data()
                            && (loss.kind == LossKind::TypeChanged && path == full
                                || full.starts_with(&format!("{path}.")))
                    });
                    if !reported || out.report.is_lossless() {
                        silent.push(format!("{from} -> {to}: {full}\n{}", out.report));
                    }
                    found.push(format!("{from}->{to} {full}"));
                }
            }
        }
    }
    assert!(silent.is_empty(), "{}", silent.join("\n"));
    for (needs, known) in [
        (["R4", "R5"], "R4->R5 ServiceRequest.patientInstruction"),
        (["R5", "R4"], "R5->R4 ServiceRequest.patientInstruction"),
    ] {
        if needs.iter().all(|n| releases.iter().any(|(r, _)| r == n)) {
            assert!(
                found.iter().any(|f| f == known),
                "{known} not in {found:#?}"
            );
        }
    }
    println!("{} changes checked", found.len());
}

/// The document of audit F-201.
#[cfg(all(feature = "r4", feature = "r5"))]
#[test]
fn strict_refuses_a_text_that_became_a_backbone() {
    let r4 = json!({
        "resourceType": "ServiceRequest", "status": "active", "intent": "order",
        "subject": {"reference": "Patient/p"},
        "patientInstruction": "nil by mouth",
        "_patientInstruction": {"id": "i"}
    });
    serde_json::from_value::<fhir::r4::resources::Resource>(r4.clone()).expect("R4 input");
    let report = convert::strict::<fhir::r4::R4, fhir::r5::R5>(&r4).unwrap_err();
    let changed: Vec<_> = report
        .of_kind(LossKind::TypeChanged)
        .map(|l| l.path.as_str())
        .collect();
    assert_eq!(changed, ["ServiceRequest.patientInstruction"]);

    let out = convert::between::<fhir::r4::R4, fhir::r5::R5>(&r4).value;
    assert!(out.get("_patientInstruction").is_none(), "{out}");
    serde_json::from_value::<fhir::r5::resources::Resource>(out).expect("R5 output");
}
