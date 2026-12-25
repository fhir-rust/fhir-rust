//! **F-85**: a root-level extension's attach path is `""`, which this
//! engine stores as NULL (`''` is NULL, `M14.39`). Until 2026-08-10 the
//! `"path"` column was `CLOB NOT NULL`, so a Patient with a US-Core-style
//! root extension was refused outright with `ORA-01400` — found by probing
//! before designing F-47 step 5's conversion, not by any of the seven
//! store tests, none of which stored a root-level extension.
//!
//! Fresh installs fix it via the nullable bounded column `create_table`
//! now emits; upgraded installs via the step-5 conversion (that half is
//! asserted in `upgrade.rs`). Needs `FHIR_ORACLE_TEST_*`; run with
//! `--test-threads=1` (`M14.5`: one shared `R5` schema).

use serde_json::json;

#[tokio::test]
async fn a_root_level_extension_round_trips_on_a_fresh_install() {
    let Some(store) = crate::live::installed(&["Patient"]).await else {
        return;
    };

    let r = json!({"resourceType": "Patient", "id": "p1",
        "extension": [{"url": "http://x.example/e", "valueString": "root"}]});
    store
        .put(&r, &fhir_oracle_store::Audit::default())
        .await
        .expect("a root-level extension must store (F-85)");
    let got = store
        .get("Patient", "p1")
        .await
        .expect("get")
        .expect("stored");
    assert_eq!(got["extension"][0]["valueString"], "root");
}
