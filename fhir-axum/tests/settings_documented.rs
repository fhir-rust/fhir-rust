//! Every setting the server reads is in the README, so that an operator can
//! know of it (`SV3.5a`).

use std::path::Path;

/// The `FHIR_AXUM_*` names written as strings in `dir`.
fn names(dir: &Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read src") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            names(&path, out);
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read source");
        for part in source.split('"').filter(|p| p.starts_with("FHIR_AXUM_")) {
            let name: String = part
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect();
            // The prefix of a computed name, and the names unit tests set.
            if name == part && !name.ends_with('_') && !name.starts_with("FHIR_AXUM_TEST_") {
                out.push(name);
            }
        }
    }
}

#[test]
fn every_setting_read_is_in_the_readme() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = std::fs::read_to_string(root.join("README.md")).expect("README");
    let mut read = Vec::new();
    names(&root.join("src"), &mut read);
    read.sort();
    read.dedup();
    assert!(read.len() > 10, "found too few names: {read:?}");
    let missing: Vec<&String> = read
        .iter()
        .filter(|name| !readme.contains(name.as_str()))
        .collect();
    assert!(missing.is_empty(), "not in README.md: {missing:?}");
}
