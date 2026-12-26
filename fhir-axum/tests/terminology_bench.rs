//! Deterministic two-size SNOMED CT® `$expand` paging correctness and
//! release-profile benchmark harness (`spec/lessons/ferrohealth/tasks.md`
//! Task 6).
//!
//! `synthetic_hierarchy_expansion_membership_and_paging_are_exact` runs in the
//! default test suite and verifies `total` plus exact `count=10` page
//! membership at `offset=0` and `offset=N-10`.
//!
//! `measure_ten_member_expansion_across_two_hierarchy_sizes` is `#[ignore]`d
//! so debug `cargo test` runs stay fast. Reproduce release measurements with:
//!
//! ```sh
//! cargo test --manifest-path fhir-axum/Cargo.toml --release --locked \
//!   --test terminology_bench measure_ten_member_expansion_across_two_hierarchy_sizes \
//!   -- --ignored --nocapture
//! ```

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axa::Environment;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use fhir::validate::Validate as _;
use fhir_axum::terminology::{check_version_evidence, VersionEvidence};
use fhir_sqlite_map::model::RelMap;
use fhir_sqlite_store::sqlite::SqliteStore;
use serde_json::Value;
use snomed::core::constants::{CORE_MODULE, IS_A, MODEL_COMPONENT_MODULE, ROOT_CONCEPT, SYNONYM};
use snomed::core::sctid::{ComponentType, SctId};
use snomed::fhir::{expand, ExpandOptions};
use tower::ServiceExt;

const VERSION: &str = "http://snomed.info/sct/900000000000207008/version/20240101";
const IMPLICIT_URL: &str = "http://snomed.info/sct?fhir_vs=isa/138875005";
const US_LANGUAGE_REFSET: &str = "900000000000509007";
const BENCH_SIZES: [usize; 2] = [2_000, 20_000];
const PAGE_COUNT: usize = 10;
const TEST_NAME: &str = "measure_ten_member_expansion_across_two_hierarchy_sizes";

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "fhir-axum-term-bench-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir scratch");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_rf2(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write fixture");
}

fn concept_id_for_index(idx: usize) -> SctId {
    if idx == 0 {
        ROOT_CONCEPT
    } else {
        SctId::compose(10_000 + idx as u64, ComponentType::Concept, None).expect("concept sctid")
    }
}

/// Write a deterministic 10-ary inferred `IS_A` hierarchy rooted at
/// `138875005` (`total_concepts >= 10`), complete with FSNs, preferred US
/// Synonyms, and `ModuleDependency` metadata for `VERSION`.
fn write_synthetic_hierarchy(root: &Path, total_concepts: usize) -> Vec<(SctId, String)> {
    assert!(
        total_concepts >= PAGE_COUNT,
        "hierarchy must hold at least one full page ({PAGE_COUNT})"
    );
    let date = "20240101";
    let fsn = "900000000000003001";
    let synonym = SYNONYM.to_string();
    let cs = "900000000000448009";
    let inferred = "900000000000011006";
    let primitive = "900000000000074008";
    let preferred = "900000000000548007";
    let modifier = "900000000000451002";

    let mut concepts = String::with_capacity(total_concepts * 64);
    concepts.push_str("id\teffectiveTime\tactive\tmoduleId\tdefinitionStatusId\n");

    let mut descriptions = String::with_capacity(total_concepts * 180);
    descriptions.push_str(
        "id\teffectiveTime\tactive\tmoduleId\tconceptId\tlanguageCode\ttypeId\tterm\tcaseSignificanceId\n",
    );

    let mut lang = String::with_capacity(total_concepts * 110);
    lang.push_str(
        "id\teffectiveTime\tactive\tmoduleId\trefsetId\treferencedComponentId\tacceptabilityId\n",
    );

    let mut rels = String::with_capacity(total_concepts * 100);
    rels.push_str(
        "id\teffectiveTime\tactive\tmoduleId\tsourceId\tdestinationId\trelationshipGroup\ttypeId\tcharacteristicTypeId\tmodifierId\n",
    );

    let mut expected = Vec::with_capacity(total_concepts);

    for i in 0..total_concepts {
        let cid = concept_id_for_index(i);
        let display = format!("Synthetic concept {i:05}");
        let fsn_term = format!("{display} (finding)");
        let fsn_id = SctId::compose(100_000 + (2 * i) as u64, ComponentType::Description, None)
            .expect("fsn id");
        let syn_id = SctId::compose(
            100_000 + (2 * i + 1) as u64,
            ComponentType::Description,
            None,
        )
        .expect("syn id");

        let _ = writeln!(concepts, "{cid}\t{date}\t1\t{CORE_MODULE}\t{primitive}");
        let _ = writeln!(
            descriptions,
            "{fsn_id}\t{date}\t1\t{CORE_MODULE}\t{cid}\ten\t{fsn}\t{fsn_term}\t{cs}"
        );
        let _ = writeln!(
            descriptions,
            "{syn_id}\t{date}\t1\t{CORE_MODULE}\t{cid}\ten\t{synonym}\t{display}\t{cs}"
        );
        let _ = writeln!(
            lang,
            "80000000-0000-4000-8000-{:012}\t{date}\t1\t{CORE_MODULE}\t{US_LANGUAGE_REFSET}\t{syn_id}\t{preferred}",
            i + 1
        );

        if i > 0 {
            let parent = concept_id_for_index((i - 1) / 10);
            let rel_id = SctId::compose(10_000 + i as u64, ComponentType::Relationship, None)
                .expect("rel id");
            let _ = writeln!(
                rels,
                "{rel_id}\t{date}\t1\t{CORE_MODULE}\t{cid}\t{parent}\t0\t{IS_A}\t{inferred}\t{modifier}"
            );
        }

        expected.push((cid, display));
    }

    let mod_dep = format!(
        "id\teffectiveTime\tactive\tmoduleId\trefsetId\treferencedComponentId\tsourceEffectiveTime\ttargetEffectiveTime\n\
         80000000-0000-4000-9000-000000000001\t{date}\t1\t{CORE_MODULE}\t900000000000534007\t{MODEL_COMPONENT_MODULE}\t{date}\t{date}\n"
    );

    write_rf2(
        root,
        "Snapshot/Terminology/sct2_Concept_Snapshot_INT_20240101.txt",
        &concepts,
    );
    write_rf2(
        root,
        "Snapshot/Terminology/sct2_Description_Snapshot-en_INT_20240101.txt",
        &descriptions,
    );
    write_rf2(
        root,
        "Snapshot/Refset/Language/der2_cRefset_LanguageSnapshot-en_INT_20240101.txt",
        &lang,
    );
    write_rf2(
        root,
        "Snapshot/Terminology/sct2_Relationship_Snapshot_INT_20240101.txt",
        &rels,
    );
    write_rf2(
        root,
        "Snapshot/Refset/Metadata/der2_ssRefset_ModuleDependencySnapshot_INT_20240101.txt",
        &mod_dep,
    );

    expected.sort_by_key(|(id, _)| *id);
    expected
}

fn verify_direct_expansion(
    store: &snomed::store::SnapshotStore,
    language_refset: SctId,
    expected: &[(SctId, String)],
    offset: usize,
) {
    let exp = expand(
        store,
        IMPLICIT_URL,
        &ExpandOptions {
            language_refset: Some(language_refset),
            count: Some(PAGE_COUNT),
            offset,
            ..Default::default()
        },
    )
    .expect("direct expand");
    assert_eq!(exp.total, expected.len());
    assert_eq!(exp.offset, offset);
    assert_eq!(exp.contains.len(), PAGE_COUNT);
    let actual: Vec<(SctId, String)> = exp
        .contains
        .iter()
        .map(|c| (c.code, c.display.clone().expect("display")))
        .collect();
    assert_eq!(actual.as_slice(), &expected[offset..offset + PAGE_COUNT]);
}

#[test]
fn synthetic_hierarchy_expansion_membership_and_paging_are_exact() {
    let lang = SctId::parse(US_LANGUAGE_REFSET).expect("lang");
    for n in [40usize, 160usize] {
        let scratch = ScratchDir::new(&format!("small-{n}"));
        let expected = write_synthetic_hierarchy(scratch.path(), n);
        let term =
            fhir_axum::terminology::load(scratch.path(), Some(VERSION.to_string()), Some(lang))
                .expect("load synthetic hierarchy");
        assert!(matches!(
            check_version_evidence(&term.store, Some(VERSION)),
            VersionEvidence::Match(_)
        ));
        verify_direct_expansion(&term.store, lang, &expected, 0);
        verify_direct_expansion(&term.store, lang, &expected, n - PAGE_COUNT);
    }
}

#[derive(Debug, Clone, Copy)]
struct StatsUs {
    min: f64,
    median: f64,
    p95: f64,
    mean: f64,
}

fn summarize_us(samples: &[Duration]) -> StatsUs {
    let mut us: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1e6).collect();
    us.sort_by(f64::total_cmp);
    let len = us.len();
    let median = if len % 2 == 1 {
        us[len / 2]
    } else {
        (us[len / 2 - 1] + us[len / 2]) / 2.0
    };
    let p95_idx = ((len * 95).div_ceil(100)).saturating_sub(1).min(len - 1);
    let total_us = us.iter().fold(0.0_f64, |acc, &x| acc + x);
    let mean = total_us / len as f64;
    StatsUs {
        min: us[0],
        median,
        p95: us[p95_idx],
        mean,
    }
}

#[cfg(target_os = "macos")]
fn parse_time_l_metric(stderr: &str, suffix: &str) -> Option<u64> {
    stderr.lines().find_map(|line| {
        let num = line.trim().strip_suffix(suffix)?.trim();
        num.parse::<u64>().ok()
    })
}

#[derive(Debug, Default)]
struct TimedChildOutput {
    stdout: String,
    max_rss_bytes: Option<u64>,
    peak_footprint_bytes: Option<u64>,
}

fn run_timed_child(envs: &[(&str, &str)]) -> TimedChildOutput {
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/time");
        c.arg("-l").arg(&exe);
        c
    } else {
        Command::new(&exe)
    };
    cmd.args(["--exact", TEST_NAME, "--ignored", "--nocapture"]);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("spawn timed child");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "bench child failed ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );

    #[cfg(target_os = "macos")]
    {
        let max_rss_bytes = parse_time_l_metric(&stderr, "maximum resident set size");
        let peak_footprint_bytes = parse_time_l_metric(&stderr, "peak memory footprint");
        assert!(
            max_rss_bytes.unwrap_or(0) > 0,
            "failed to parse /usr/bin/time -l maximum resident set size from:\n{stderr}"
        );
        TimedChildOutput {
            stdout,
            max_rss_bytes,
            peak_footprint_bytes,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = stderr;
        TimedChildOutput {
            stdout,
            max_rss_bytes: None,
            peak_footprint_bytes: None,
        }
    }
}

fn run_load_rss_child() {
    let rf2_dir = std::env::var("FHIR_AXUM_BENCH_RF2").expect("FHIR_AXUM_BENCH_RF2");
    let lang = SctId::parse(US_LANGUAGE_REFSET).expect("lang");
    let t0 = Instant::now();
    let term =
        fhir_axum::terminology::load(Path::new(&rf2_dir), Some(VERSION.to_string()), Some(lang))
            .expect("load rf2");
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;
    let count = term.store.concept_count();
    std::hint::black_box(&term);
    println!("load_rss concepts={count} single_load_ms={elapsed_ms:.2}");
}

fn run_bench_child() {
    let rf2_dir = std::env::var("FHIR_AXUM_BENCH_RF2").expect("FHIR_AXUM_BENCH_RF2");
    let n: usize = std::env::var("FHIR_AXUM_BENCH_CHILD_N")
        .expect("FHIR_AXUM_BENCH_CHILD_N")
        .parse()
        .expect("usize n");
    let lang = SctId::parse(US_LANGUAGE_REFSET).expect("lang");

    let mut expected: Vec<(SctId, String)> = (0..n)
        .map(|i| (concept_id_for_index(i), format!("Synthetic concept {i:05}")))
        .collect();
    expected.sort_by_key(|(id, _)| *id);

    let mut cold_loads = Vec::with_capacity(5);
    let mut final_term = None;
    for _ in 0..5 {
        let t0 = Instant::now();
        let term = fhir_axum::terminology::load(
            Path::new(&rf2_dir),
            Some(VERSION.to_string()),
            Some(lang),
        )
        .expect("load rf2");
        cold_loads.push(t0.elapsed());
        final_term = Some(term);
    }
    let cold_stats = summarize_us(&cold_loads);
    let term = final_term.expect("loaded");
    assert_eq!(term.store.concept_count(), n);
    fhir_axum::terminology::install(term).expect("install terminology");
    let installed = fhir_axum::terminology::get().expect("installed");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        use pasetors::claims::Claims;
        use pasetors::keys::Generate;

        let kp = pasetors::keys::AsymmetricKeyPair::<pasetors::version4::V4>::generate()
            .expect("kp");
        let mut claims = Claims::new().expect("claims");
        claims.subject("bench-tester").expect("subject");
        let token = pasetors::version4::PublicToken::sign(&kp.secret, &claims.to_string().expect("claims json"), None, None).expect("sign");

        let scratch = ScratchDir::new(&format!("http-{n}"));
        let assets_dir = scratch.path().join("assets");
        let export_dir = scratch.path().join("exports");
        std::fs::create_dir_all(&assets_dir).expect("assets dir");
        let db = scratch.path().join("fhir.sqlite");

        let src_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../fhir-sqlite/crates/fhir-sqlite-map/assets");
        let bytes = std::fs::read(src_assets.join("fhir-sqlite-relmap-r4.json.gz")).expect("relmap");
        let mut map = RelMap::from_gz_bytes(&bytes).expect("decode");
        map.resources
            .retain(|name, _| matches!(name.as_str(), "CodeSystem" | "ValueSet"));
        let narrowed = map.to_gz_bytes().expect("encode");
        std::fs::write(assets_dir.join("fhir-sqlite-relmap-r4.json.gz"), narrowed).expect("write");
        let store = SqliteStore::open(&db, Arc::new(map)).await.expect("open");
        store.init("bench-r4").await.expect("init");

        std::env::set_var(
            fhir_axum::auth::ENV_PUBLIC_KEY,
            hex::encode(kp.public.as_bytes()),
        );
        std::env::set_var("FHIR_AXUM_BACKEND", "sqlite");
        std::env::set_var("FHIR_AXUM_DB", &db);
        std::env::set_var("FHIR_AXUM_ASSETS", &assets_dir);
        std::env::set_var("FHIR_AXUM_EXPORT_DIR", &export_dir);
        std::env::remove_var(fhir_axum::terminology::ENV_RF2);

        let (_ctx, router) = fhir_axum::app::boot(Environment::Test)
            .await
            .expect("boot app");

        let late_offset = n - PAGE_COUNT;
        verify_direct_expansion(&installed.store, lang, &expected, 0);
        verify_direct_expansion(&installed.store, lang, &expected, late_offset);

        let auth_header = format!("Bearer {token}");
        let encoded_url = "http%3A%2F%2Fsnomed.info%2Fsct%3Ffhir_vs%3Disa%2F138875005";

        // Correctness verification over the full HTTP layer before any timing.
        for offset in [0usize, late_offset] {
            let uri =
                format!("/r4/ValueSet/$expand?url={encoded_url}&count={PAGE_COUNT}&offset={offset}");
            let res = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(&uri)
                        .header(header::AUTHORIZATION, &auth_header)
                        .body(Body::empty())
                        .expect("req"),
                )
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::OK, "{uri}");
            let body = to_bytes(res.into_body(), 4 * 1024 * 1024)
                .await
                .expect("body");
            let parsed: fhir::r4::resources::ValueSet =
                serde_json::from_slice(&body).expect("typed ValueSet");
            let issues = parsed.validate();
            assert!(issues.is_empty(), "R4 ValueSet validation failed: {issues:?}");

            let val: Value = serde_json::from_slice(&body).expect("json");
            assert_eq!(val["expansion"]["total"], n);
            assert_eq!(val["expansion"]["offset"], offset);
            let contains = val["expansion"]["contains"].as_array().expect("contains");
            assert_eq!(contains.len(), PAGE_COUNT);
            let actual: Vec<(SctId, String)> = contains
                .iter()
                .map(|c| {
                    (
                        SctId::parse(c["code"].as_str().expect("code")).expect("sctid"),
                        c["display"].as_str().expect("display").to_string(),
                    )
                })
                .collect();
            assert_eq!(actual.as_slice(), &expected[offset..offset + PAGE_COUNT]);
        }

        // Timed warmed direct calls vs full HTTP router calls.
        let mut results = Vec::new();
        for offset in [0usize, late_offset] {
            for _ in 0..10 {
                let exp = expand(
                    &installed.store,
                    IMPLICIT_URL,
                    &ExpandOptions {
                        language_refset: Some(lang),
                        count: Some(PAGE_COUNT),
                        offset,
                        ..Default::default()
                    },
                )
                .expect("warmup");
                std::hint::black_box(exp);
            }
            let mut direct_samples = Vec::with_capacity(60);
            for _ in 0..60 {
                let t0 = Instant::now();
                let exp = expand(
                    &installed.store,
                    IMPLICIT_URL,
                    &ExpandOptions {
                        language_refset: Some(lang),
                        count: Some(PAGE_COUNT),
                        offset,
                        ..Default::default()
                    },
                )
                .expect("direct");
                direct_samples.push(t0.elapsed());
                std::hint::black_box(exp);
            }

            let uri =
                format!("/r4/ValueSet/$expand?url={encoded_url}&count={PAGE_COUNT}&offset={offset}");
            for _ in 0..10 {
                let res = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(&uri)
                            .header(header::AUTHORIZATION, &auth_header)
                            .body(Body::empty())
                            .expect("req"),
                    )
                    .await
                    .expect("warmup oneshot");
                let bytes = to_bytes(res.into_body(), 4 * 1024 * 1024)
                    .await
                    .expect("body");
                std::hint::black_box(bytes);
            }
            let mut http_samples = Vec::with_capacity(60);
            for _ in 0..60 {
                let t0 = Instant::now();
                let res = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(&uri)
                            .header(header::AUTHORIZATION, &auth_header)
                            .body(Body::empty())
                            .expect("req"),
                    )
                    .await
                    .expect("oneshot");
                assert_eq!(res.status(), StatusCode::OK);
                let bytes = to_bytes(res.into_body(), 4 * 1024 * 1024)
                    .await
                    .expect("body");
                http_samples.push(t0.elapsed());
                std::hint::black_box(bytes);
            }

            results.push((offset, summarize_us(&direct_samples), summarize_us(&http_samples)));
        }

        println!(
            "size={n} cold_load_ms(min={:.2}, median={:.2}, mean={:.2})",
            cold_stats.min / 1e3,
            cold_stats.median / 1e3,
            cold_stats.mean / 1e3
        );
        for (offset, d, h) in results {
            println!(
                "size={n} offset={offset} direct_us(min={:.1}, median={:.1}, p95={:.1}, mean={:.1}) http_us(min={:.1}, median={:.1}, p95={:.1}, mean={:.1})",
                d.min, d.median, d.p95, d.mean, h.min, h.median, h.p95, h.mean
            );
        }
    });
}

#[test]
#[ignore = "release-profile benchmark; run with cargo test --release --locked --test terminology_bench -- --ignored --nocapture"]
fn measure_ten_member_expansion_across_two_hierarchy_sizes() {
    match std::env::var("FHIR_AXUM_BENCH_CHILD_MODE").ok().as_deref() {
        Some("baseline") => (),
        Some("load_rss") => run_load_rss_child(),
        Some("bench") => run_bench_child(),
        Some(other) => panic!("unexpected FHIR_AXUM_BENCH_CHILD_MODE={other}"),
        None => {
            let baseline = run_timed_child(&[("FHIR_AXUM_BENCH_CHILD_MODE", "baseline")]);
            if let (Some(rss), Some(foot)) = (baseline.max_rss_bytes, baseline.peak_footprint_bytes)
            {
                println!(
                    "baseline max_rss_mib={:.2} peak_footprint_mib={:.2}",
                    rss as f64 / (1024.0 * 1024.0),
                    foot as f64 / (1024.0 * 1024.0)
                );
            }

            for n in BENCH_SIZES {
                let scratch = ScratchDir::new(&format!("rf2-{n}"));
                let _expected = write_synthetic_hierarchy(scratch.path(), n);
                let rf2_str = scratch.path().to_str().expect("utf8 path");

                let load_rss = run_timed_child(&[
                    ("FHIR_AXUM_BENCH_CHILD_MODE", "load_rss"),
                    ("FHIR_AXUM_BENCH_RF2", rf2_str),
                ]);
                print!("{}", load_rss.stdout);
                if let (Some(rss), Some(foot), Some(base_rss), Some(base_foot)) = (
                    load_rss.max_rss_bytes,
                    load_rss.peak_footprint_bytes,
                    baseline.max_rss_bytes,
                    baseline.peak_footprint_bytes,
                ) {
                    println!(
                        "size={n} load_max_rss_mib={:.2} (delta={:+.2} MiB) load_peak_footprint_mib={:.2} (delta={:+.2} MiB)",
                        rss as f64 / (1024.0 * 1024.0),
                        (rss as f64 - base_rss as f64) / (1024.0 * 1024.0),
                        foot as f64 / (1024.0 * 1024.0),
                        (foot as f64 - base_foot as f64) / (1024.0 * 1024.0),
                    );
                }

                let n_str = n.to_string();
                let bench = run_timed_child(&[
                    ("FHIR_AXUM_BENCH_CHILD_MODE", "bench"),
                    ("FHIR_AXUM_BENCH_RF2", rf2_str),
                    ("FHIR_AXUM_BENCH_CHILD_N", &n_str),
                ]);
                print!("{}", bench.stdout);
                if let (Some(rss), Some(foot)) = (bench.max_rss_bytes, bench.peak_footprint_bytes) {
                    println!(
                        "size={n} bench_http_max_rss_mib={:.2} bench_http_peak_footprint_mib={:.2}",
                        rss as f64 / (1024.0 * 1024.0),
                        foot as f64 / (1024.0 * 1024.0),
                    );
                }
            }
        }
    }
}
