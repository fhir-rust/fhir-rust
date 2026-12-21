//! The `fhir-codegen` binary: argument handling, and that what it writes for a release
//! is what is committed for it.

use std::path::PathBuf;
use std::process::{Command, Output};

fn fhir(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fhir-codegen"))
        .args(args)
        .output()
        .expect("run the generator")
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn bad_command_lines_fail_with_the_reason_and_usage() {
    let cases: &[(&[&str], &str)] = &[
        (&[], "no release given"),
        (&["r99"], "unknown release \"r99\""),
        (&["r4", "--out"], "--out needs a directory"),
        (&["--help"], "Showing usage."),
        (&["-h"], "Showing usage."),
        (&["r5"], "refusing to regenerate over fhir-r5/src"),
    ];
    for (args, reason) in cases {
        let output = fhir(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?} succeeded");
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(
            stderr.contains("Usage: cargo run -p fhir-codegen -- <release>"),
            "{args:?}"
        );
        assert!(output.stdout.is_empty(), "{args:?} started generating");
    }
}

#[test]
fn random_tables_reproduce_the_committed_file() {
    let out = scratch("generator-cli-random-tables-r4.rs");
    let output = fhir(&[
        "r4",
        "--random-tables",
        "--out",
        out.to_str().expect("utf-8"),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("R4 random-generation tables"), "{stdout}");
    let committed = fhir_codegen::random_tables_gen::default_path(fhir_codegen::Version::R4);
    let read = |p: &PathBuf| std::fs::read_to_string(p).expect("read tables");
    assert!(
        read(&out) == read(&committed),
        "r4 tables differ from the committed file"
    );
}

#[test]
fn random_tables_for_r5_need_no_out() {
    // Unlike the model, R5's tables are wholly generated, so there is no
    // hand-written prose to protect and no --out to insist on. Write them to
    // the default path only after checking the arguments parse: the run
    // itself rewrites nothing when the committed file is current (R8.12).
    let output = fhir(&["r5", "--random-tables"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_unwritable_output_directory_is_reported() {
    let file = scratch("generator-cli-not-a-directory");
    std::fs::write(&file, "x").expect("write");
    let output = fhir(&["r4", "--out", file.to_str().expect("utf-8")]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("generation failed: "), "{stderr}");
}

#[test]
fn generating_into_a_directory_reproduces_the_committed_module() {
    let out = scratch("generator-cli-r4");
    let output = fhir(&["--out", out.to_str().expect("utf-8"), "4.0.1"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Generating R4 into "), "{stdout}");
    let committed = fhir_codegen::workspace_root().join("fhir-r4/src");
    for file in ["resources.rs", "resources/patient.rs", "types/coding.rs"] {
        let read = |root: &PathBuf| std::fs::read_to_string(root.join(file)).expect(file);
        assert!(read(&out) == read(&committed), "{file} differs");
    }
}
