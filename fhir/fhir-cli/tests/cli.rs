//! The `fhir` binary end to end: what it prints, how it fails, and that a seed
//! reproduces its output.

use std::process::{Command, Output};

use serde_json::Value;

fn fhir(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fhir"))
        .args(args)
        .output()
        .expect("run fhir")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("utf-8")
}

#[test]
fn a_failed_run_leaves_the_output_file_alone() {
    let dir = std::env::temp_dir().join(format!("fhir-cli-keep-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("keep.json");
    std::fs::write(&path, "precious").unwrap();
    let out = path.to_str().unwrap();

    let failed = fhir(&["fake", "-s", "1", "NotAResource", "-o", out]);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "precious");

    let ok = fhir(&["fake", "-s", "1", "Patient", "-o", out]);
    assert!(ok.status.success());
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"Patient\"")
    );
    let names: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(
        names.len(),
        1,
        "a temporary file was left behind: {names:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn out_of_range_size_options_are_usage_errors() {
    for args in [
        ["fake", "--max-depth", "17"].as_slice(),
        &["fake", "--max-repeat", "0"],
        &["fake", "--max-repeat", "1001"],
        &["fake", "--message", "--focus", "1001"],
    ] {
        assert_eq!(fhir(args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn releases_into_a_closed_pipe_succeeds() {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_fhir"))
        .arg("releases")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn one_resource_is_a_marked_json_object() {
    let json: Value =
        serde_json::from_str(&stdout(&fhir(&["fake", "-s", "1", "Patient"]))).unwrap();
    assert_eq!(json["resourceType"], "Patient");
    assert_eq!(json["meta"]["security"][0]["code"], "HTEST");
}

/// The seed that a run without `--seed` printed to stderr.
fn printed_seed(output: &Output) -> u64 {
    let note = String::from_utf8_lossy(&output.stderr);
    note.strip_prefix("fhir: seed ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|seed| seed.parse().ok())
        .unwrap_or_else(|| panic!("no seed in {note:?}"))
}

#[test]
fn the_printed_seed_repeats_the_run_exactly() {
    for args in [
        ["fake"].as_slice(),
        &["fake", "-n", "3", "Patient", "Observation"],
        &[
            "fake", "-r", "r4", "-n", "5", "-f", "ndjson", "--fill", "0.8",
        ],
        &["fake", "--message", "--focus", "2", "-f", "json"],
    ] {
        let first = fhir(args);
        let seed = printed_seed(&first).to_string();
        for option in ["--seed", "-s"] {
            let again = fhir(&[args, &[option, &seed]].concat());
            assert_eq!(stdout(&first), stdout(&again), "{args:?} {option} {seed}");
            assert!(again.stderr.is_empty(), "a given seed is not reported");
        }
    }
}

#[test]
fn each_run_without_a_seed_gets_a_random_one() {
    let runs: Vec<Output> = (0..4).map(|_| fhir(&["fake", "Patient"])).collect();
    let seeds: std::collections::HashSet<u64> = runs.iter().map(printed_seed).collect();
    let outputs: std::collections::HashSet<String> = runs.iter().map(stdout).collect();
    assert_eq!((seeds.len(), outputs.len()), (4, 4));

    // Random, not the time: a clock in nanoseconds would be within the hour.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for seed in seeds {
        let apart = now.abs_diff(u128::from(seed));
        assert!(apart > 3_600_000_000_000, "{seed} is the clock");
    }
}

#[test]
fn every_u64_is_a_seed_and_nothing_else_is() {
    for seed in ["0", "18446744073709551615"] {
        stdout(&fhir(&["fake", "--seed", seed, "Patient"]));
    }
    for seed in ["-1", "18446744073709551616", "x", ""] {
        let refused = fhir(&["fake", &format!("--seed={seed}"), "Patient"]);
        assert_eq!(refused.status.code(), Some(2), "{seed:?}");
    }
}

#[test]
fn a_seed_reproduces_the_output_and_its_absence_is_reported() {
    let a = stdout(&fhir(&["fake", "-s", "42", "-n", "3"]));
    let b = stdout(&fhir(&["fake", "-s", "42", "-n", "3"]));
    assert_eq!(a, b);

    // Without --seed the random one goes to stderr, never into the data.
    let unseeded = fhir(&["fake", "Patient"]);
    let note = String::from_utf8_lossy(&unseeded.stderr);
    assert!(note.contains("pass --seed"), "{note}");
    let data: Value = serde_json::from_str(&stdout(&unseeded)).unwrap();
    assert_eq!(data["resourceType"], "Patient");

    let quiet = fhir(&["fake", "-q", "Patient"]);
    assert!(quiet.stderr.is_empty());
}

#[test]
fn count_gives_an_array_and_ndjson_gives_lines() {
    let array: Value = serde_json::from_str(&stdout(&fhir(&[
        "fake", "-s", "2", "-n", "4", "-f", "json",
    ])))
    .unwrap();
    assert_eq!(array.as_array().map(Vec::len), Some(4));

    let pretty: Value =
        serde_json::from_str(&stdout(&fhir(&["fake", "-s", "2", "-n", "2"]))).unwrap();
    assert_eq!(pretty.as_array().map(Vec::len), Some(2));

    let ndjson = stdout(&fhir(&[
        "fake",
        "-s",
        "2",
        "-n",
        "5",
        "-f",
        "ndjson",
        "Observation",
    ]));
    let lines: Vec<&str> = ndjson.lines().collect();
    assert_eq!(lines.len(), 5);
    for line in lines {
        let v: Value = serde_json::from_str(line).unwrap();
        assert_eq!(v["resourceType"], "Observation");
    }
}

#[test]
fn types_restrict_the_draw() {
    let out = stdout(&fhir(&[
        "fake",
        "-s",
        "3",
        "-n",
        "20",
        "-f",
        "ndjson",
        "Patient",
        "Encounter",
    ]));
    for line in out.lines() {
        let t = serde_json::from_str::<Value>(line).unwrap()["resourceType"].clone();
        assert!(t == "Patient" || t == "Encounter", "{t}");
    }
}

#[test]
fn messages_are_bundles_headed_by_a_message_header() {
    let json: Value = serde_json::from_str(&stdout(&fhir(&[
        "fake",
        "-s",
        "4",
        "--message",
        "--focus",
        "2",
    ])))
    .unwrap();
    assert_eq!(json["type"], "message");
    assert_eq!(
        json["entry"][0]["resource"]["resourceType"],
        "MessageHeader"
    );
    assert_eq!(json["entry"].as_array().map(Vec::len), Some(3));

    let chosen: Value =
        serde_json::from_str(&stdout(&fhir(&["fake", "-s", "4", "--message", "Patient"]))).unwrap();
    assert_eq!(chosen["entry"][1]["resource"]["resourceType"], "Patient");
}

#[test]
fn other_releases_are_selectable() {
    let r4: Value =
        serde_json::from_str(&stdout(&fhir(&["fake", "-r", "r4", "-s", "5", "Patient"]))).unwrap();
    assert_eq!(
        r4["meta"]["security"][0]["system"],
        "http://terminology.hl7.org/CodeSystem/v3-ActReason"
    );
    let r3: Value =
        serde_json::from_str(&stdout(&fhir(&["fake", "-r", "r3", "-s", "5", "Patient"]))).unwrap();
    assert_eq!(
        r3["meta"]["security"][0]["system"],
        "http://hl7.org/fhir/v3/ActReason"
    );
}

#[test]
fn types_and_releases_list_what_is_built_in() {
    let types = stdout(&fhir(&["types", "-r", "r4"]));
    assert!(types.lines().any(|l| l == "Patient"));
    assert_eq!(types.lines().count(), 146);

    let releases = stdout(&fhir(&["releases"]));
    assert!(releases.lines().any(|l| l.starts_with("r5\t")));
}

/// With nothing asked for, there is nothing to get wrong: help, and success.
/// An installer's check runs the command this way.
#[test]
fn a_bare_command_prints_help_and_succeeds() {
    let bare = fhir(&[]);
    let help = stdout(&bare);
    assert!(help.contains("Usage: fhir"), "{help}");
    for command in ["fake", "types", "releases"] {
        assert!(help.contains(command), "{command}: {help}");
    }
    assert_eq!(help, stdout(&fhir(&["--help"])));
    assert!(bare.stderr.is_empty(), "{:?}", bare.stderr);
}

#[test]
fn errors_are_one_line_and_exit_non_zero() {
    let unknown = fhir(&["fake", "NotAResource"]);
    assert_eq!(unknown.status.code(), Some(1));
    let err = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        err.contains("has no resource type named \"NotAResource\""),
        "{err}"
    );

    // Usage errors are clap's: exit 2.
    let bad_fill = fhir(&["fake", "--fill", "3"]);
    assert_eq!(bad_fill.status.code(), Some(2));

    #[cfg(not(feature = "r6"))]
    {
        let r6 = fhir(&["fake", "-r", "r6"]);
        assert_eq!(r6.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&r6.stderr).contains("--features r6"));
    }
}

#[test]
fn output_can_go_to_a_file() {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fhir-cli-output.json");
    let _ = std::fs::remove_file(&path);
    let out = fhir(&[
        "fake",
        "-q",
        "-s",
        "6",
        "-o",
        path.to_str().unwrap(),
        "Patient",
    ]);
    assert!(stdout(&out).is_empty());
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(json["resourceType"], "Patient");
}

#[cfg(unix)]
#[test]
fn output_can_go_to_something_that_is_not_a_regular_file() {
    // Renaming a finished file into place would replace the device.
    let out = fhir(&["fake", "-q", "-s", "6", "-o", "/dev/stdout", "Patient"]);
    let json: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(json["resourceType"], "Patient");

    let full = fhir(&["fake", "-q", "-o", "/", "Patient"]);
    assert_eq!(full.status.code(), Some(1));
    let error = String::from_utf8_lossy(&full.stderr);
    assert!(error.contains("/: "), "{error}");
}

#[test]
fn help_shows_examples() {
    let help = stdout(&fhir(&["fake", "--help"]));
    assert!(help.contains("fhir fake -s 42"), "{help}");
}
