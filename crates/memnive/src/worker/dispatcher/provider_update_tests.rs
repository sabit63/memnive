use super::*;
use crate::providers::registry::Registry;
use memnive_core::ApiKey;

const SAVED: &str = "synthetic-saved-key";

fn inline_test(mut definition: Value) -> Value {
    let id = definition
        .as_object_mut()
        .unwrap()
        .remove("providerId")
        .unwrap();
    json!({"providerId":id,"configuration":definition})
}

#[test]
fn peer_cannot_check_or_introduce_server_environment_credentials() {
    let (_home, paths) = home();
    let (mut d, mut local) = admin_worker(&paths, None, None);
    Arc::get_mut(&mut d.work).unwrap().generation_probe = Some(Ok(()));
    let check = "admin.provider.credential.check";
    let credential = json!({"kind":"environment","variableName":"OPENAI_API_KEY"});
    let mut definition = embedding(EMBEDDING, 40321);
    d.call(&mut local, "admin.provider.add", definition.clone());
    definition["credential"] = credential.clone();
    let revision = d.config().unwrap().revision;
    let path = paths.root.join("providers.v1.json");
    let before = fs::read(&path).unwrap();
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let mut remote = cli(&mut d, "global-admin");
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    d.expect_error("SCOPE_DENIED", &mut remote, check, credential.clone());
    d.context = relay::Context::Operation {
        time_zone: None,
        persona_enabled: false,
    };
    let mut add = definition.clone();
    add["providerId"] = json!("new-vector");
    let mut masked = add.clone();
    masked["apiKey"] = json!(SAVED);
    let mut update = definition.clone();
    update["expectedConfigRevision"] = json!(revision);
    let generation = json!({"providerId":GENERATION,"kind":"generation","model":"gpt-6-luna"});
    for (method, input) in [
        (
            check,
            json!({"kind":"environment","variableName":"UNKNOWN_TEST_KEY"}),
        ),
        ("admin.provider.add", add.clone()),
        ("admin.provider.add", masked),
        ("admin.provider.test", inline_test(add.clone())),
        (UPDATE, update.clone()),
        ("admin.provider.add", generation.clone()),
        ("admin.provider.test", inline_test(generation.clone())),
    ] {
        d.expect_error("SCOPE_DENIED", &mut remote, method, input);
    }
    d.expect_error(
        "SCOPE_DENIED",
        &mut dashboard,
        DASHBOARD_ADMIN,
        update_request(revision, &definition),
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(d.config().unwrap().revision, revision);

    // A peer-supplied key must not authorize later use of the model's default variable.
    let mut keyed = generation.clone();
    keyed["apiKey"] = json!(SAVED);
    d.call(&mut remote, "admin.provider.add", keyed);
    let mut clear = generation.clone();
    clear["apiKey"] = Value::Null;
    d.expect_error(
        "SCOPE_DENIED",
        &mut remote,
        "admin.provider.test",
        inline_test(clear),
    );

    d.context = relay::Context::Local;
    d.expect_error("SCOPE_DENIED", &mut remote, check, credential.clone());
    assert_eq!(
        d.call(&mut local, check, credential.clone())["state"],
        "available"
    );
    d.call(&mut local, "admin.provider.add", add);
    d.call(&mut local, UPDATE, update);
    let mut test = generation;
    test["credential"] = credential;
    test["apiKey"] = Value::Null;
    assert_eq!(
        d.call(&mut local, "admin.provider.test", inline_test(test))["status"],
        "passed"
    );
}

#[test]
fn peer_embedding_requests_require_the_exact_registered_url_even_without_server_keys() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let definition = embedding(EMBEDDING, 40321);
    d.call(&mut admin, "admin.provider.add", definition.clone());
    let revision = d.config().unwrap().revision;
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let mut remote = cli(&mut d, "global-admin");
    for keyed in [false, true] {
        let mut candidate = embedding("new-vector", 40321);
        if keyed {
            candidate["apiKey"] = json!(SAVED);
        }
        d.expect_error(
            "SCOPE_DENIED",
            &mut remote,
            "admin.provider.add",
            candidate.clone(),
        );
        d.expect_error(
            "SCOPE_DENIED",
            &mut remote,
            "admin.provider.test",
            inline_test(candidate.clone()),
        );
        candidate["providerId"] = json!(EMBEDDING);
        assert!(
            d.prepare_provider_test(&inline_test(candidate.clone()), &Value::Null, true)
                .is_ok()
        );
        for endpoint in ["http://127.0.0.1:40321/v2", "http://127.0.0.1:40322/v1"] {
            candidate["endpoint"] = json!(endpoint);
            d.expect_error(
                "SCOPE_DENIED",
                &mut remote,
                "admin.provider.test",
                inline_test(candidate.clone()),
            );
            let mut update = candidate.clone();
            update["expectedConfigRevision"] = json!(revision);
            d.expect_error("SCOPE_DENIED", &mut remote, UPDATE, update);
        }
    }
    assert_eq!(d.config().unwrap().revision, revision);
}

#[test]
fn peer_credential_catalog_does_not_report_server_environment_availability() {
    let (_home, paths) = home();
    let (mut d, mut local) = admin_worker(&paths, None, None);
    let mut definition = embedding(EMBEDDING, 40321);
    definition["credential"] = json!({"kind":"environment","variableName":"OPENAI_API_KEY"});
    d.call(&mut local, "admin.provider.add", definition);
    let method = "admin.provider.credentials";
    let catalog = d.call(&mut local, method, json!({}));
    assert_eq!(catalog["providers"][0]["credentialState"], "available");
    assert_eq!(
        catalog["generationModels"][0]["credentialState"],
        "available"
    );
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let mut remote = cli(&mut d, "global-admin");
    let catalog = d.call(&mut remote, method, json!({}));
    assert_eq!(catalog["providers"][0]["credentialState"], "missing");
    assert_eq!(catalog["generationModels"][0]["credentialState"], "missing");
}

#[test]
fn peer_environment_credentials_are_bound_to_the_registered_provider_and_endpoint() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let mut definition = embedding(EMBEDDING, 40321);
    definition["credential"] = json!({"kind":"environment","variableName":"MISSING_TEST_KEY"});
    d.call(&mut admin, "admin.provider.add", definition.clone());
    let revision = d.config().unwrap().revision;
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let mut remote = cli(&mut d, "global-admin");
    d.context = relay::Context::Operation {
        time_zone: None,
        persona_enabled: false,
    };
    let mut changed = definition.clone();
    changed["credential"]["variableName"] = json!("OTHER_KEY");
    let mut moved = definition.clone();
    moved["endpoint"] = json!("http://127.0.0.1:1/v1");
    let mut path = definition.clone();
    path["endpoint"] = json!("http://127.0.0.1:40321/v2");
    // CLI updates inherit an omitted reference on the same origin.
    let mut inherited = path.clone();
    inherited.as_object_mut().unwrap().remove("credential");
    inherited["expectedConfigRevision"] = json!(revision);
    d.expect_error("SCOPE_DENIED", &mut remote, UPDATE, inherited);
    for mut input in [changed, moved, path] {
        d.expect_error(
            "SCOPE_DENIED",
            &mut remote,
            "admin.provider.test",
            inline_test(input.clone()),
        );
        input["expectedConfigRevision"] = json!(revision);
        d.expect_error("SCOPE_DENIED", &mut remote, UPDATE, input);
    }
    let mut update = definition.clone();
    update["expectedConfigRevision"] = json!(revision);
    update["maxChars"] = json!(1700);
    d.call(&mut remote, UPDATE, update);
    // The registered pair can reach credential resolution without an HTTP call.
    let result = d.call(&mut remote, "admin.provider.test", inline_test(definition));
    assert_eq!(result["diagnostic"]["code"], "CREDENTIAL_MISSING");
}

#[test]
fn old_success_cannot_erase_an_updated_providers_failure() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    Arc::get_mut(&mut d.work).unwrap().generation_probe = Some(Ok(()));
    let mut definition =
        json!({"providerId":GENERATION,"kind":"generation","model":"gpt-6-luna","apiKey":SAVED});
    d.call(&mut admin, "admin.provider.add", definition.clone());
    let probe = d
        .prepare_provider_test(&json!({"providerId":GENERATION}), &Value::Null, false)
        .unwrap();
    definition["apiKey"] = json!("replacement");
    definition["expectedConfigRevision"] = json!(d.config().unwrap().revision as f64);
    d.call(&mut admin, UPDATE, definition);
    let current = Registry::new(&paths.root.join("providers.v1.json"))
        .get(GENERATION)
        .unwrap()
        .unwrap();
    d.work.observe(&current, Err("AUTHENTICATION_FAILED"));
    assert_eq!(probe.run(&Cancel::new()).unwrap()["status"], "passed");
    assert_eq!(d.work.last_failure(&current), Some("AUTHENTICATION_FAILED"));
}

#[test]
fn catalog_sync_failure_returns_the_recovered_revision() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let mut definition = embedding(EMBEDDING, 40321);
    d.call(&mut admin, "admin.provider.add", definition.clone());
    let config = d.config().unwrap();
    let before = config.revision;
    definition["expectedConfigRevision"] = json!(before);
    definition["maxChars"] = json!(1700);
    let path = paths.root.join("providers.v1.json");
    let registry = Registry::new(&path);
    let result = d
        .update_provider(
            &definition,
            config,
            registry.read().unwrap(),
            false,
            |catalog, next| {
                registry.update(catalog, next)?;
                Err(std::io::Error::other("directory sync failed after rename").into())
            },
        )
        .unwrap();
    assert_eq!(result["configRevision"], before + 1);
    assert_eq!(d.config().unwrap().revision, before + 1);
    assert_eq!(registry.read().unwrap()["providers"][0]["maxChars"], 1700);
    assert!(!paths.root.join("provider-update.v1.json").exists());
    assert!(!d.work.update_pending());
}

#[test]
fn pending_provider_recovery_keeps_worker_diagnostics_and_stop_available() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut d, "system-read");
    fs::create_dir(paths.root.join("provider-update.v1.json")).unwrap();
    d.work.set_update_pending(true);
    assert_eq!(
        d.call(&mut admin, "admin.worker.status", json!({}))["state"],
        "ready"
    );
    assert_eq!(
        d.call(&mut system, "system.status", json!({}))["workerState"],
        "ready"
    );
    assert_eq!(
        d.call(&mut admin, "admin.worker.stop", json!({}))["state"],
        "stopping"
    );
    assert!(d.work.update_pending());
}

#[test]
fn live_recovery_preserves_manual_edits_and_rejects_the_pending_revision() {
    use crate::providers::registry::Update;
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let mut definition = embedding(EMBEDDING, 40321);
    d.call(&mut admin, "admin.provider.add", definition.clone());
    let catalog = Registry::new(&paths.root.join("providers.v1.json"))
        .read()
        .unwrap();
    let mut config = d.config().unwrap();
    config.revision += 1;
    Update::begin(&paths.root, &catalog, &config).unwrap();
    config.persona_id = Some("mira".into());
    crate::platform::config::save(&paths.root.join("config.json"), &config).unwrap();
    d.work.set_update_pending(true);
    definition["expectedConfigRevision"] = json!(config.revision);
    d.expect_error("CONFLICT", &mut admin, UPDATE, definition);
    assert!(!d.work.update_pending());
    let restored = d.config().unwrap();
    assert_eq!(restored.persona_id, config.persona_id);
    assert!(restored.revision > config.revision);
    assert_eq!(
        logged(&paths.root.join("logs"), "PROVIDER_UPDATE_MISMATCH").len(),
        1
    );
}

#[tokio::test]
async fn mismatched_provider_journal_is_quarantined_and_fences_stale_writes() {
    use crate::providers::registry::Update;
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let mut definition = embedding(EMBEDDING, 40321);
    d.call(&mut admin, "admin.provider.add", definition.clone());
    let catalog = Registry::new(&paths.root.join("providers.v1.json"))
        .read()
        .unwrap();
    let mut config = d.config().unwrap();
    let before = config.revision;
    config.revision += 1;
    Update::begin(&paths.root, &catalog, &config).unwrap();
    drop(d);
    let journal = paths.root.join("provider-update.v1.json");
    let original = fs::read(&journal).unwrap();
    config.revision = before;
    config.persona_id = Some("mira".into());
    crate::platform::config::save(&paths.root.join("config.json"), &config).unwrap();
    let worker = crate::Worker::start_initialized(&paths.home, None)
        .await
        .unwrap();
    let mut connection = worker.connect().await.unwrap();
    let hello = request_connection(
        &mut connection,
        "system.hello",
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    )
    .await;
    assert!(valid_hello_output(&hello["result"]), "{hello}");
    for method in ["admin.worker.status", "admin.worker.stop"] {
        let reply = request_connection(&mut connection, method, json!({})).await;
        assert_eq!(reply["result"]["ok"], true, "{reply}");
    }
    drop(connection);
    worker.shutdown().await.unwrap();
    assert!(!journal.exists());
    let backup = fs::read_dir(&paths.root)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "corrupt"))
        .unwrap();
    assert_eq!(fs::read(backup).unwrap(), original);
    assert_eq!(
        logged(&paths.root.join("logs"), "PROVIDER_UPDATE_MISMATCH").len(),
        1
    );
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    assert!(d.config().unwrap().revision > before);
    assert_eq!(d.config().unwrap().persona_id.as_deref(), Some("mira"));
    definition["expectedConfigRevision"] = json!(before);
    d.expect_error("CONFLICT", &mut admin, UPDATE, definition);
}

#[tokio::test]
async fn interrupted_provider_update_recovers_once_at_the_catalog_commit_point() {
    use crate::providers::registry::{Provider, Update};
    for published in 0..=2 {
        let (_home, paths) = home();
        let (mut d, mut admin) = admin_worker(&paths, None, None);
        let mut definition = json!({"providerId":GENERATION,"kind":"generation","model":"gpt-6-luna","apiKey":SAVED});
        d.call(&mut admin, "admin.provider.add", definition.clone());
        let path = paths.root.join("providers.v1.json");
        let registry = Registry::new(&path);
        let document = registry.read().unwrap();
        let mut config = d.config().unwrap();
        let before = config.revision;
        let prepared = d.prepare_config(&mut config).unwrap();
        Update::begin(&paths.root, &document, &config).unwrap();
        definition["apiKey"] = json!("replacement");
        let new = Provider::new(definition, Utc::now().to_rfc3339()).unwrap();
        if published > 0 {
            registry.update(document, &new).unwrap();
        }
        if published == 2 {
            prepared.commit().unwrap();
        } else if published == 1 {
            // Force the config rename to fail after publishing the catalog.
            let path = paths.root.join("config.json");
            let saved = paths.root.join("saved-config");
            if path.exists() {
                fs::rename(&path, &saved).unwrap();
            }
            fs::create_dir(&path).unwrap();
            assert!(prepared.commit().is_err());
            assert!(Update::recover(&paths.root).is_err());
            fs::remove_dir(&path).unwrap();
            if saved.exists() {
                fs::rename(saved, path).unwrap();
            }
            assert_eq!(d.config().unwrap().revision, before);
        } else {
            drop(prepared);
        }
        drop(d);
        let journal = paths.root.join("provider-update.v1.json");
        let bytes = fs::read_to_string(&journal).unwrap();
        assert!(!bytes.contains(SAVED) && !bytes.contains("replacement"));
        let worker = crate::Worker::start_initialized(&paths.home, None)
            .await
            .unwrap();
        worker.shutdown().await.unwrap();
        assert!(!journal.exists());
        Update::recover(&paths.root).unwrap();
        let d = setup(&paths, None, None);
        assert_eq!(
            d.config().unwrap().revision,
            before + i64::from(published > 0)
        );
        let current = registry.get(GENERATION).unwrap().unwrap();
        assert_eq!(
            current.saved_key(),
            Some(if published > 0 { "replacement" } else { SAVED })
        );
    }
}

#[test]
fn switching_generation_service_requires_a_key_decision_and_resets_the_old_reference() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    dispatcher.call(
        &mut admin,
        "admin.provider.add",
        json!({
            "providerId":GENERATION, "kind":"generation", "model":"gpt-6-luna", "apiKey":SAVED,
            "credential":{"kind":"environment","variableName":"OLD_SERVICE_KEY"}
        }),
    );
    let path = paths.root.join("providers.v1.json");
    let registry = Registry::new(&path);
    let before = registry.read().unwrap();
    let revision = dispatcher.config().unwrap().revision;
    let configuration = json!({"kind":"generation","model":"claude-haiku-5-5"});
    let mut change = configuration.clone();
    change["providerId"] = json!(GENERATION);
    change["expectedConfigRevision"] = json!(revision);
    for (method, input) in [
        (UPDATE, change.clone()),
        (
            "admin.provider.test",
            json!({"providerId":GENERATION,"configuration":configuration}),
        ),
    ] {
        let reply = dispatcher.send(&mut admin, method, input);
        assert_error("FAILED_PRECONDITION", &reply);
        assert_eq!(reply["error"]["data"]["reason"], "CREDENTIAL_MISSING");
        assert!(!reply.to_string().contains(SAVED));
    }
    assert_eq!(registry.read().unwrap(), before);
    assert_eq!(dispatcher.config().unwrap().revision, revision);

    change["apiKey"] = Value::Null;
    let updated = dispatcher.call(&mut admin, UPDATE, change.clone());
    let provider = registry.get(GENERATION).unwrap().unwrap();
    assert!(provider.saved_key().is_none());
    assert_eq!(provider.credential(), Some("ANTHROPIC_API_KEY"));

    change["expectedConfigRevision"] = updated["configRevision"].clone();
    change["model"] = json!("gpt-6-luna");
    change["apiKey"] = json!("replacement-key");
    dispatcher.call(&mut admin, UPDATE, change);
    let provider = registry.get(GENERATION).unwrap().unwrap();
    assert_eq!(provider.saved_key(), Some("replacement-key"));
    assert_eq!(provider.credential(), Some("OPENAI_API_KEY"));
}

#[test]
fn embedding_key_stays_on_the_same_origin() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut add = embedding(EMBEDDING, 40321);
    add["apiKey"] = json!(SAVED);
    dispatcher.call(&mut admin, "admin.provider.add", add);
    let mut change = embedding(EMBEDDING, 40322);
    change["expectedConfigRevision"] = json!(dispatcher.config().unwrap().revision);
    dispatcher.expect_error("FAILED_PRECONDITION", &mut admin, UPDATE, change.clone());
    change["endpoint"] = json!("http://127.0.0.1:40321/v2");
    dispatcher.call(&mut admin, UPDATE, change);
    let path = paths.root.join("providers.v1.json");
    let provider = Registry::new(&path).get(EMBEDDING).unwrap().unwrap();
    assert_eq!(provider.saved_key(), Some(SAVED));
}

#[test]
fn provider_list_continues_after_a_removed_cursor_entry() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    for id in ["c", "a", "b"] {
        dispatcher.call(&mut admin, "admin.provider.add", embedding(id, 40321));
    }
    let list = "admin.provider.list";
    let first = dispatcher.call(&mut admin, list, json!({"limit":2}));
    assert_eq!(first["items"][1]["providerId"], "b");
    dispatcher.call(
        &mut admin,
        "admin.provider.remove",
        json!({"providerId":"b"}),
    );
    let last = dispatcher.call(
        &mut admin,
        list,
        json!({"limit":1, "cursor":first["nextCursor"]}),
    );
    assert_eq!(last["items"][0]["providerId"], "c");
    assert!(last.get("nextCursor").is_none());
}

#[test]
fn cli_update_keeps_custom_environment_and_saved_key_until_removed() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut input = embedding(EMBEDDING, 40321);
    let mut add = input.clone();
    add["apiKey"] = json!(SAVED);
    add["credential"] = json!({"kind":"environment","variableName":"CUSTOM_TEST_KEY"});
    dispatcher.call(&mut admin, "admin.provider.add", add);
    input["expectedConfigRevision"] = json!(dispatcher.config().unwrap().revision);
    input["maxChars"] = json!(1700);
    let result = dispatcher.call(&mut admin, UPDATE, input.clone());
    assert!(!result.to_string().contains(SAVED));
    let path = paths.root.join("providers.v1.json");
    let registry = Registry::new(&path);
    let provider = registry.get(EMBEDDING).unwrap().unwrap();
    assert_eq!(provider.credential(), Some("CUSTOM_TEST_KEY"));
    assert_eq!(provider.saved_key(), Some(SAVED));
    input["expectedConfigRevision"] = result["configRevision"].clone();
    input["apiKey"] = Value::Null;
    dispatcher.call(&mut admin, UPDATE, input);
    assert!(
        registry
            .get(EMBEDDING)
            .unwrap()
            .unwrap()
            .saved_key()
            .is_none()
    );
}

#[test]
fn update_replaces_settings_in_place_and_resolves_saved_credentials() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut dashboard = dashboard_session(&mut dispatcher, "global-admin", None);
    let path = paths.root.join("providers.v1.json");
    let registry = Registry::new(&path);
    let settings = json!({"providerId":GENERATION,"kind":"generation","model":"gpt-6-luna"});
    let mut add = settings.clone();
    add["apiKey"] = json!(SAVED);
    add["credential"] = json!({"kind":"environment","variableName":"OPENAI_API_KEY"});
    let added = dispatcher.call(&mut admin, "admin.provider.add", add);
    assert!(!added.to_string().contains(SAVED));
    dispatcher.call(
        &mut admin,
        "admin.provider.add",
        embedding(EMBEDDING, 40321),
    );
    choose(&mut dispatcher, &mut admin, Some(GENERATION), None);
    let before = registry.read().unwrap();
    let revision = dispatcher.config().unwrap().revision;
    let updated = update_provider(&mut dispatcher, &mut dashboard, &settings);
    assert_eq!(
        updated,
        json!({"provider":added,"configRevision":revision + 1})
    );
    let after = registry.read().unwrap();
    let entry = &after["providers"][0];
    assert_eq!(entry["recordId"], before["providers"][0]["recordId"]);
    assert_eq!(entry["createdAt"], before["providers"][0]["createdAt"]);
    assert_eq!(after["providers"][1], before["providers"][1]);
    assert!(entry.get("credential").is_none());
    assert_eq!(dispatcher.config().unwrap().revision, revision + 1);
    assert_eq!(entry["apiKey"], SAVED);

    let transient = json!({"variableName":"OPENAI_API_KEY","value":"synthetic-transient"});
    let credential = |dispatcher: &CoreDispatcher<'_>, supplied: &Value| {
        let provider = registry.get(GENERATION).unwrap().unwrap();
        dispatcher
            .work
            .credential(&provider, supplied)
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        credential(&dispatcher, &transient),
        ApiKey::new(SAVED).unwrap()
    );
    #[cfg(feature = "cli")]
    assert!(
        crate::provider_credentials::selected_provider_credentials(
            &dispatcher.call(&mut admin, "admin.provider.list", json!({})),
            &dispatcher.call(&mut admin, "admin.provider.credentials", json!({})),
        )
        .is_empty()
    );
    let credentials = dispatcher.send(
        &mut dashboard,
        DASHBOARD_ADMIN,
        json!({"schemaVersion":1,"operation":"admin.provider.credentials","input":{}}),
    );
    let credentials = returned("admin.provider.credentials", &credentials["result"]);
    assert_eq!(credentials["providers"][0]["credentialState"], "saved");
    assert_eq!(
        credentials["providers"][0]["credential"]["variableName"],
        "OPENAI_API_KEY"
    );
    assert!(!credentials.to_string().contains(SAVED));
    let listed = dispatcher.call(&mut admin, "admin.provider.list", json!({}));
    assert!(!listed.to_string().contains(SAVED));

    assert_eq!(
        update_provider(&mut dispatcher, &mut dashboard, &settings),
        updated
    );
    assert_eq!(registry.read().unwrap(), after);
    assert_eq!(dispatcher.config().unwrap().revision, revision + 1);
    let mut rotate = settings.clone();
    rotate["apiKey"] = json!("synthetic-rotated-key");
    assert_eq!(
        update_provider(&mut dispatcher, &mut dashboard, &rotate),
        json!({"provider":added,"configRevision":revision + 2})
    );
    assert_eq!(
        credential(&dispatcher, &transient),
        ApiKey::new("synthetic-rotated-key").unwrap()
    );
    let mut clear = settings;
    clear["apiKey"] = Value::Null;
    update_provider(&mut dispatcher, &mut dashboard, &clear);
    assert!(
        registry.read().unwrap()["providers"][0]
            .get("apiKey")
            .is_none()
    );
    assert_eq!(
        credential(&dispatcher, &transient),
        ApiKey::new("synthetic-transient").unwrap()
    );
    assert_eq!(
        credential(&dispatcher, &Value::Null),
        ApiKey::new(KEY).unwrap()
    );
    assert_eq!(
        credential(&dispatcher, &json!({"variableName":"OTHER","value":SAVED})),
        ApiKey::new(KEY).unwrap()
    );
    #[cfg(feature = "cli")]
    assert!(
        crate::provider_credentials::selected_provider_credentials(
            &dispatcher.call(&mut admin, "admin.provider.list", json!({})),
            &dispatcher.call(&mut admin, "admin.provider.credentials", json!({})),
        )
        .contains("OPENAI_API_KEY")
    );
}

#[test]
fn inline_probe_can_inherit_clear_or_override_a_saved_key_without_writing() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    Arc::get_mut(&mut dispatcher.work).unwrap().generation_probe = Some(Ok(()));
    dispatcher.call(
        &mut admin,
        "admin.provider.add",
        json!({
            "providerId":GENERATION,"kind":"generation","model":"claude-haiku-5-5","apiKey":SAVED
        }),
    );
    let path = paths.root.join("providers.v1.json");
    let before = fs::read(&path).unwrap();
    for (key, passed) in [
        (None, true),
        (Some(Value::Null), false),
        (Some(json!("synthetic-probe")), true),
    ] {
        let mut configuration = json!({"kind":"generation","model":"claude-haiku-5-5"});
        if let Some(key) = key {
            configuration["apiKey"] = key;
        }
        let result = dispatcher.call(
            &mut admin,
            "admin.provider.test",
            json!({"providerId":GENERATION,"configuration":configuration}),
        );
        assert!(!result.to_string().contains(SAVED));
        assert!(!result.to_string().contains("synthetic-probe"));
        if passed {
            assert_eq!(result["status"], "passed");
        } else {
            assert_eq!(result["diagnostic"]["code"], "CREDENTIAL_MISSING");
        }
    }
    // A Vector endpoint tried under the same ID gets no key.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut configuration = embedding(GENERATION, listener.local_addr().unwrap().port());
    configuration.as_object_mut().unwrap().remove("providerId");
    let server = thread::spawn(move || serve_embedding(&listener, None, &[1.0, 0.0]));
    let result = dispatcher.call(
        &mut admin,
        "admin.provider.test",
        json!({"providerId":GENERATION,"configuration":configuration}),
    );
    assert_eq!(result["status"], "passed");
    server.join().unwrap();
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn update_of_an_ai_model_selected_as_vector_by_hand_is_saved() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut dashboard = dashboard_session(&mut dispatcher, "global-admin", None);
    let mut settings = json!({"providerId":GENERATION,"kind":"generation","model":"gpt-6-luna"});
    dispatcher.call(&mut admin, "admin.provider.add", settings.clone());
    let mut config = dispatcher.config().unwrap();
    config.provider_selection.vector = Some(GENERATION.to_owned());
    crate::platform::config::save(&paths.root.join("config.json"), &config).unwrap();
    settings["apiKey"] = json!(SAVED);
    update_provider(&mut dispatcher, &mut dashboard, &settings);
    let registry = Registry::new(&paths.root.join("providers.v1.json"))
        .read()
        .unwrap();
    assert_eq!(registry["providers"][0]["apiKey"], SAVED);
}

#[test]
fn dashboard_update_checks_grant_revision_identity_and_kind() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = project(&mut dispatcher, &mut admin, "provider-settings");
    permit(&mut dispatcher, &mut admin, &scope, false, true);
    let revision = dispatcher.config().unwrap().revision;
    let input = embedding(EMBEDDING, 40321);
    dispatcher.call(&mut admin, "admin.provider.add", input.clone());
    dispatcher.expect_error("INVALID_ARGUMENT", &mut admin, UPDATE, input.clone());
    let mut stale = input.clone();
    stale["expectedConfigRevision"] = json!(revision - 1);
    dispatcher.expect_error("CONFLICT", &mut admin, UPDATE, stale);
    for kind in ["scoped", "system-read"] {
        let mut dashboard =
            dashboard_session(&mut dispatcher, kind, (kind == "scoped").then_some(&scope));
        dispatcher.expect_error(
            "SCOPE_DENIED",
            &mut dashboard,
            DASHBOARD_ADMIN,
            update_request(revision, &input),
        );
    }
    let mut dashboard = dashboard_session(&mut dispatcher, "global-admin", None);
    for (error, request) in [
        ("CONFLICT", update_request(revision - 1, &input)),
        (
            "NOT_FOUND",
            update_request(revision, &embedding("unknown", 40321)),
        ),
        (
            "INVALID_ARGUMENT",
            update_request(
                revision,
                &json!({"providerId":EMBEDDING,"kind":"generation","model":"gpt-6-luna"}),
            ),
        ),
    ] {
        dispatcher.expect_error(error, &mut dashboard, DASHBOARD_ADMIN, request);
    }
    assert_eq!(dispatcher.config().unwrap().revision, revision);
}

#[test]
fn selected_vector_updates_keep_or_rebuild_existing_vectors_by_target() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = configured_project(&mut dispatcher, &mut admin, "vector-update", false, true);
    let mut dashboard = dashboard_session(&mut dispatcher, "global-admin", None);
    let target = |dispatcher: &CoreDispatcher<'_>| {
        let provider = dispatcher
            .work
            .selected(
                crate::worker::work::Capability::Vector,
                &dispatcher.config().unwrap(),
            )
            .unwrap();
        dispatcher.work.target(&provider)
    };
    let old = target(&dispatcher);
    save(&dispatcher, &scope, "already embedded");
    let seeded = FakeEmbedder {
        target: old,
        send: |texts: &[&str], _: &Cancel| Ok(vec![vec![1.0, 0.0]; texts.len()]),
    };
    seed_vector_step(
        dispatcher.core().unwrap(),
        scope.parse().unwrap(),
        &seeded,
        1,
    );
    let epoch = dispatcher.work.lock().vector_epoch;
    let threads = dispatcher.start_work().unwrap();
    let mut settings = embedding(EMBEDDING, 40321);
    settings["minSimilarity"] = json!(0.9);
    update_provider(&mut dispatcher, &mut dashboard, &settings);
    assert_eq!(target(&dispatcher).id, old.id);
    assert_eq!(dispatcher.work.lock().vector_epoch, epoch);
    assert_eq!(
        missing_memory(dispatcher.core().unwrap(), &old, &scope, 1),
        0
    );

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    settings["endpoint"] = json!(format!("http://{}/updated", listener.local_addr().unwrap()));
    let server = thread::spawn(move || {
        let request = serve_embedding(&listener, None, &[1.0, 0.0]);
        assert_eq!(request["input"].as_array().unwrap().len(), 1);
    });
    update_provider(&mut dispatcher, &mut dashboard, &settings);
    let next = target(&dispatcher);
    assert_ne!(next.id, old.id);
    let core = dispatcher.core().unwrap();
    wait_until(|| {
        missing_memory(core, &old, &scope, 1) == 1 && missing_memory(core, &next, &scope, 1) == 0
    });
    drop(threads);
    server.join().unwrap();
}
