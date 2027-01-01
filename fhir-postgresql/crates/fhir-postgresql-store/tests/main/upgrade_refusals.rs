//! `upgrade` must refuse, with a reason, whenever it cannot know what is
//! installed or cannot change it safely (O10.4).

use fhir_postgresql_map::model::ColTy;
use fhir_postgresql_store::UpgradeOpts;
use serde_json::json;

use crate::support::{connect, fresh, raw, reduced_map};
use crate::upgrade::with_multiple_birth_moved;

async fn refusal(store: &fhir_postgresql_store::Store, why: &str) {
    let err = store
        .upgrade("next", true)
        .await
        .expect_err("upgrade must refuse");
    assert!(err.to_string().contains(why), "expected {why:?}: {err}");
}

#[tokio::test]
async fn upgrade_refuses_what_it_cannot_verify_or_migrate() {
    let Some(map) = reduced_map("cov_upgrade_none", &["Patient"]) else {
        return;
    };
    let absent = connect(map).await;
    absent.drop_schema().await.expect("drop");
    refusal(&absent, "is not installed").await;

    let Some(store) = fresh("cov_upgrade", &["Patient"]).await else {
        return;
    };
    store
        .put(&json!({"resourceType": "Patient", "id": "p", "active": true}))
        .await
        .expect("put");

    // A column type change needs a manual migration, flag or no flag.
    let mut retyped = store.map().clone();
    let col = retyped
        .resources
        .get_mut("Patient")
        .expect("Patient")
        .tables[0]
        .cols
        .iter_mut()
        .find(|c| c.name == "active")
        .expect("active");
    col.ty = ColTy::Text;
    refusal(&connect(retyped).await, "changed type").await;
    assert_eq!(
        store.installed_checksum().await.expect("probe").as_deref(),
        Some("reduced-checksum"),
        "a refused upgrade records nothing"
    );

    // The stored map is the only record of the installed shape.
    for (value, why) in [
        ("abcd", "stored map asset unreadable"),
        ("zz", "bad hex asset"),
    ] {
        store
            .execute_raw_for_test(&format!(
                "UPDATE fhir_postgresql_meta SET value = '{value}' WHERE key = 'map_asset'"
            ))
            .await
            .expect("corrupt");
        refusal(&store, why).await;
    }
    store
        .execute_raw_for_test("DELETE FROM fhir_postgresql_meta WHERE key = 'map_asset'")
        .await
        .expect("remove");
    refusal(&store, "predates upgrade support").await;
    assert!(store.get("Patient", "p").await.expect("get").is_some());
}

/// Re-shredding cannot follow a renamed base table. It must say so and leave
/// every row where it was, even with destructive changes allowed.
#[tokio::test]
async fn a_renamed_base_table_is_refused_and_keeps_its_data() {
    let Some(store) = fresh("cov_upgrade_rename", &["Patient"]).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "active": true});
    store.put(&doc).await.expect("put");

    let mut renamed = store.map().clone();
    renamed
        .resources
        .get_mut("Patient")
        .expect("Patient")
        .tables[0]
        .name = "patient_new".into();
    let renamed = connect(renamed).await;
    refusal(&renamed, "moved column").await;
    let err = renamed
        .upgrade_with(
            "next",
            UpgradeOpts {
                allow_destructive: true,
                reshred_moved: true,
            },
        )
        .await
        .expect_err("re-shred must refuse a base rename");
    assert!(err.to_string().contains("base table renamed"), "{err}");

    let got = store.get("Patient", "p").await.expect("get").expect("kept");
    assert_eq!(got.resource, doc);
}

/// A new map without the resource whose column moved: there is nowhere to carry
/// the data, so it stays.
#[tokio::test]
async fn a_resource_the_new_map_lacks_is_refused_and_keeps_its_data() {
    let types = ["Patient", "Practitioner"];
    let Some(store) = fresh("cov_upgrade_dropped", &types).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "active": true});
    store.put(&doc).await.expect("put");

    // Practitioner now has what Patient had, so its columns read as moved.
    let mut without = store.map().clone();
    let patient = without.resources.remove("Patient").expect("Patient");
    let target = without.resources.get_mut("Practitioner").expect("kept");
    let known: Vec<String> = target.tables[0]
        .cols
        .iter()
        .map(|c| c.name.clone())
        .collect();
    for col in &patient.tables[0].cols {
        if !known.contains(&col.name) {
            target.tables[0].cols.push(col.clone());
        }
    }
    let opts = UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let err = connect(without)
        .await
        .upgrade_with("next", opts)
        .await
        .expect_err("nowhere to carry it");
    let why = "Patient has moved columns but the new map does not carry";
    assert!(err.to_string().contains(why), "{err}");
    let got = store.get("Patient", "p").await.expect("get").expect("kept");
    assert_eq!(got.resource, doc);
}

/// O10.4c: a re-shred reads each resource back and compares it before any old
/// column is dropped. A trigger changes a name as it is rewritten, standing for
/// any fault that would lose data: the old shape and the data must survive.
#[tokio::test]
async fn a_reshred_that_reads_back_differently_is_undone() {
    let Some(store) = fresh("cov_upgrade_verify", &["Patient"]).await else {
        return;
    };
    let doc = json!({"resourceType": "Patient", "id": "p", "multipleBirthBoolean": true,
                     "name": [{"family": "Twin"}]});
    store.put(&doc).await.expect("put");
    for sql in [
        "CREATE FUNCTION garble() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN NEW.family = 'changed'; RETURN NEW; END $$",
        "CREATE TRIGGER garble BEFORE INSERT ON patient_name \
         FOR EACH ROW EXECUTE FUNCTION garble()",
    ] {
        store.execute_raw_for_test(sql).await.expect(sql);
    }
    let map = with_multiple_birth_moved(store.map());
    let opts = UpgradeOpts {
        allow_destructive: true,
        reshred_moved: true,
    };
    let new = connect(map).await;
    let result = new.upgrade_with("next", opts).await;
    let err = result.expect_err("it differs").to_string();
    assert!(
        err.contains("re-shred verification failed for Patient/p"),
        "{err}"
    );
    let sum = store.installed_checksum().await.expect("checksum");
    assert_eq!(sum.as_deref(), Some("reduced-checksum"));
    let got = store.get("Patient", "p").await.expect("get").expect("kept");
    assert_eq!(got.resource, doc);
    store.drop_schema().await.expect("drop");
}

/// Finding 32: a failure to read what is installed is reported as it is. It is
/// neither "not installed" nor a reason to install again.
#[tokio::test]
async fn an_unreadable_meta_table_is_reported_as_it_is() {
    const SCHEMA: &str = "refuse_no_access";
    let Some(_owner) = fresh(SCHEMA, &["Basic"]).await else {
        return;
    };
    let map = reduced_map(SCHEMA, &["Basic"]).expect("a database is there");
    let admin = raw().await;
    admin
        .batch_execute(&format!(
            "DO $$ BEGIN \
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'fhir_no_access') THEN \
                 CREATE ROLE fhir_no_access LOGIN PASSWORD 'fhir-no-access'; \
               END IF; \
             END $$; \
             GRANT USAGE ON SCHEMA \"{SCHEMA}\" TO fhir_no_access"
        ))
        .await
        .expect("a role with no right to read");
    let mut cfg = fhir_postgresql_store::pg_config(None).expect("cfg");
    cfg.user("fhir_no_access").password("fhir-no-access");
    let store = fhir_postgresql_store::Store::connect(cfg, std::sync::Arc::new(map))
        .await
        .expect("connect");
    for (what, err) in [
        ("init", store.init("reduced-checksum").await.err()),
        ("upgrade", store.upgrade("next", false).await.err()),
    ] {
        let err = format!("{:?}", err.expect(what));
        assert!(err.contains("permission denied"), "{what}: {err}");
        assert!(!err.contains("is not installed"), "{what}: {err}");
    }
}
