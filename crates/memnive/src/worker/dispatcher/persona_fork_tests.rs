use super::*;

const FORK: &str = "admin.persona.fork";

fn seed_json(name: &str) -> String {
    json!({"name":name,"profile":format!("Profile of {name}"),"beliefs":[],
        "values":[{"id":"care","statement":"Care","rigidity":"preference","priority":0.5}],
        "learning_direction":format!("Guide {name}")})
    .to_string()
}

fn create_source(d: &mut CoreDispatcher<'_>, admin: &mut Session) {
    d.call(admin, "admin.persona.create", json!({
        "personaId":"source", "dryRun":false, "seedJson":seed_json("Original"),
        "backgroundsJson":json!([{"text":"Shared"},{"text":"Private","partner_id":USER}]).to_string()
    }));
    config::select_persona(d.paths, Some("source"));
}

fn preview(id: &str) -> Value {
    json!({"sourcePersonaId":"source","personaId":id,"seedJson":seed_json("Edited"),
        "notes":"all","backgrounds":"all","directionPolicy":"effective","dryRun":true})
}

fn approved(mut input: Value, plan: &Value) -> Value {
    input["dryRun"] = json!(false);
    for field in ["expectedSourceGeneration", "expectedSnapshotDigest"] {
        input[field] = plan[field].clone();
    }
    input
}

fn direction(d: &mut CoreDispatcher<'_>, admin: &mut Session, statement: Option<&str>) {
    let before = d.call(
        admin,
        "admin.persona.direction.show",
        json!({"personaId":"source"}),
    );
    let mut input = json!({"personaId":"source","action":"clear",
        "expectedStateVersion":before["stateVersion"],"expectedPersonaGeneration":before["personaGeneration"]});
    if let Some(statement) = statement {
        input["action"] = json!("set");
        input["statement"] = json!(statement);
    }
    d.call(admin, "admin.persona.direction.update", input);
}

#[test]
fn fork_binds_the_copy_choice_and_source_icon_to_the_reviewed_snapshot() {
    use crate::worker::tests::icon;
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    let update = "admin.persona.icon.update";
    let default = preview("plain");
    let missing = d.call(&mut admin, FORK, default.clone());
    assert_eq!(missing["copyIcon"], false);
    assert_eq!(missing["sourceIconPresent"], false);
    assert!(missing["sourceIconSha256"].is_null());
    let first = d.call(
        &mut admin,
        update,
        json!({"personaId":"source","icon":icon(10)}),
    );
    let present = d.call(&mut admin, FORK, default.clone());
    assert_eq!(present["sourceIconPresent"], true);
    assert_eq!(present["snapshotDigest"], missing["snapshotDigest"]);
    let mut copy = preview("copy");
    copy["copyIcon"] = json!(true);
    let plan = d.call(&mut admin, FORK, copy.clone());
    assert_eq!(present["sourceIconSha256"], plan["sourceIconSha256"]);
    assert_eq!(plan["copyIcon"], true);
    assert_eq!(plan["sourceIconPresent"], true);
    assert_eq!(
        plan["sourceIconSha256"],
        crate::encoding::sha256_hex(STANDARD.decode(first["icon"].as_str().unwrap()).unwrap())
    );
    d.expect_error(
        "CONFLICT",
        &mut admin,
        FORK,
        approved(preview("copy"), &plan),
    );
    let second = d.call(
        &mut admin,
        update,
        json!({"personaId":"source","icon":icon(240)}),
    );
    d.expect_error("CONFLICT", &mut admin, FORK, approved(copy.clone(), &plan));
    d.call(&mut admin, FORK, approved(default, &present));
    let plan = d.call(&mut admin, FORK, copy.clone());
    d.call(&mut admin, FORK, approved(copy, &plan));
    d.call(
        &mut admin,
        update,
        json!({"personaId":"source","icon":null}),
    );
    let inventory = d.call(&mut admin, "admin.persona.inventory", json!({}));
    let entries = inventory["personas"].as_array().unwrap();
    let entry = |id: &str| entries.iter().find(|p| p["personaId"] == id).unwrap();
    assert_eq!(entry("copy")["icon"], second["icon"]);
    assert!(entry("plain")["icon"].is_null());
    assert!(entry("source")["icon"].is_null());
}

#[test]
fn fork_copies_selected_layers_in_save_order_and_replays_partial_import() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    direction(&mut d, &mut admin, Some("Private guidance"));
    let ids = d
        .with_directory_persona(&paths.home, |p, _| {
            let mut ids = vec![];
            for (text, at) in [
                ("repeat", 900),
                ("skip", 400),
                ("token ghp_synthetic12345678901234567890", 100),
                ("repeat", 50),
            ] {
                ids.push(p.record_note(USER, text, at, &Cancel::new())?.to_string());
            }
            Ok(ids)
        })
        .unwrap()
        .unwrap();
    for day in 1..=6 {
        pair(&d, &paths.home, day * 86_400_000, day * 86_400_000 + 1);
    }
    rusqlite::Connection::open(paths.root.join("personas/source/persona.db")).unwrap()
        .execute_batch("INSERT INTO value_trace(value_id,trace_id,stance) SELECT 'care',trace_id,'support' FROM experience_trace").unwrap();
    let mut input = preview("copy");
    input["notes"] = json!([ids[3], ids[2], ids[0]]);
    input["workBoundary"] = json!(true);
    input["additionalNotesJson"] =
        json!(json!(["repeat",{"text":"another ghp_synthetic12345678901234567890"}]).to_string());
    input["additionalBackgroundsJson"] =
        json!(json!([{"text":"Summary ghp_synthetic12345678901234567890"},{"text":"Public ghp_synthetic12345678901234567890","scope":"global"}]).to_string());
    d.expect_error("INVALID_ARGUMENT", &mut admin, FORK, input.clone());
    input["allowGlobalAdditionalBackgrounds"] = json!(true);
    let plan = d.call(&mut admin, FORK, input.clone());
    assert_eq!(plan["noteCount"], 5);
    assert_eq!(plan["contextPreview"]["notesIncluded"], 5);
    assert_eq!(plan["contextPreview"]["notesOmitted"], 0);
    assert_eq!(plan["globalBackgroundCount"], 2);
    assert_eq!(plan["privateBackgroundCount"], 2);
    assert_eq!(plan["sourceWorkBoundary"], false);
    assert_eq!(plan["targetWorkBoundary"], true);
    assert_eq!(plan["valueChanges"][0]["valueId"], "care");
    assert_ne!(
        plan["valueChanges"][0]["seedLevel"],
        plan["valueChanges"][0]["level"]
    );
    let dir = paths.root.join("personas/copy");
    assert!(!dir.exists());
    let apply = approved(input, &plan);
    assert_eq!(d.call(&mut admin, FORK, apply.clone()), plan);
    let settings = d.config().unwrap();
    assert!(settings.work_boundary("copy"));
    assert!(!settings.learns("copy") && !settings.embeds("copy"));
    // Simulate a crash after all layers were written but before the final receipt.
    let file = dir.join("creation.v1.json");
    let bytes = fs::read(&file).unwrap();
    assert!(bytes.len() < 1024);
    let mut receipt: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(receipt.as_object().unwrap().len(), 4);
    receipt["complete"] = json!(false);
    config::write_secure(&file, &serde_json::to_vec(&receipt).unwrap()).unwrap();
    assert_eq!(
        d.call(&mut admin, FORK, apply.clone())["creationState"],
        "resume"
    );
    assert_eq!(fs::read(&file).unwrap(), bytes);
    config::select_persona(&paths, Some("copy"));
    d.with_directory_persona(&paths.home, |p, _| {
        assert_eq!(p.seed()?.name, "Edited");
        assert_eq!(
            p.seed()?.learning_direction.as_deref(),
            Some("Guide Edited")
        );
        assert_eq!(
            p.effective_learning_direction()?.statement.as_deref(),
            Some("Private guidance")
        );
        let values = p.list_values()?;
        assert_eq!(values[0].level, values[0].seed_level);
        let notes = p.export_notes(USER, &Cancel::new())?;
        assert_eq!(notes.len(), 5);
        assert_eq!(notes[0].occurred_at, Some(900));
        assert_eq!(notes[2].occurred_at, Some(50));
        for i in [0, 2, 3] {
            assert_eq!(notes[i].text, "repeat");
        }
        assert!(notes[1].text.starts_with("token [REDACTED:"));
        assert!(notes[4].text.starts_with("another [REDACTED:"));
        let docs = p.export_backgrounds(USER, &Cancel::new())?;
        assert_eq!(docs.len(), 4);
        assert_eq!(docs[0].text, "Shared");
        assert!(docs[1].text.starts_with("Public [REDACTED:"));
        assert_eq!(docs[2].text, "Private");
        assert!(docs[3].text.starts_with("Summary [REDACTED:"));
        assert!(docs.iter().all(|b| !b.text.contains("ghp_synthetic")));
        assert!(
            docs[2..]
                .iter()
                .all(|b| b.scope == psynive_core::BeliefScope::Partner(USER.into()))
        );
        Ok(())
    })
    .unwrap()
    .unwrap();
    let template = d.call(
        &mut admin,
        "admin.persona.export",
        json!({"personaId":"copy"}),
    );
    assert_eq!(template["backgroundCount"], 2);
    assert!(!template.to_string().contains("Summary"));
    assert!(!template.to_string().contains("Private"));
    fs::rename(
        paths.root.join("personas/source"),
        paths.home.join("removed"),
    )
    .unwrap();
    assert_eq!(
        d.call(&mut admin, FORK, apply.clone())["creationState"],
        "alreadyComplete"
    );
    let mut different = apply;
    different["notes"] = json!("none");
    d.expect_error("CONFLICT", &mut admin, FORK, different);
}

#[test]
fn fork_resolves_direction_without_rewriting_the_seed() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    direction(&mut d, &mut admin, Some("Guide Edited"));
    for (id, policy, kind, statement) in [
        ("same", "effective", "seed", Some("Guide Edited")),
        ("suppressed", "none", "cleared", None),
        ("cleared", "effective", "cleared", None),
        ("fresh", "new-seed", "seed", Some("Guide Edited")),
    ] {
        if id == "cleared" {
            direction(&mut d, &mut admin, None);
        }
        let mut input = preview(id);
        input["directionPolicy"] = json!(policy);
        let plan = d.call(&mut admin, FORK, input.clone());
        assert_eq!(
            plan["targetDirection"],
            json!({"source":kind,"statement":statement})
        );
        d.call(&mut admin, FORK, approved(input, &plan));
        let current = d.call(
            &mut admin,
            "admin.persona.direction.show",
            json!({"personaId":id}),
        );
        assert_eq!(current["source"], kind);
        assert_eq!(current["statement"], json!(statement));
    }
}

#[test]
fn fork_rejects_changed_removed_or_recreated_source_and_incomplete_resume() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    let input = preview("copy");
    let plan = d.call(&mut admin, FORK, input.clone());
    let apply = approved(input.clone(), &plan);
    d.with_directory_persona(&paths.home, |p, _| {
        Ok(p.record_note(USER, "new", 1, &Cancel::new())?)
    })
    .unwrap();
    d.expect_error("CONFLICT", &mut admin, FORK, apply);
    let plan = d.call(&mut admin, FORK, input.clone());
    let apply = approved(input.clone(), &plan);
    let source = paths.root.join("personas/source");
    fs::rename(&source, paths.home.join("removed")).unwrap();
    d.expect_error("CONFLICT", &mut admin, FORK, apply.clone());
    config::select_persona(&paths, None);
    create_source(&mut d, &mut admin);
    assert_ne!(
        d.call(&mut admin, FORK, input.clone())["sourceGeneration"],
        plan["sourceGeneration"]
    );
    d.expect_error("CONFLICT", &mut admin, FORK, apply);
    let plan = d.call(&mut admin, FORK, input.clone());
    let apply = approved(input, &plan);
    d.call(&mut admin, FORK, apply.clone());
    let file = paths.root.join("personas/copy/creation.v1.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    receipt["complete"] = json!(false);
    config::write_secure(&file, &serde_json::to_vec(&receipt).unwrap()).unwrap();
    direction(&mut d, &mut admin, None);
    d.expect_error("CONFLICT", &mut admin, FORK, apply);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap(),
        receipt
    );
}

#[test]
fn fork_rejects_unsafe_sources_and_unauthorized_clients() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let input = preview("copy");
    d.expect_error("NOT_FOUND", &mut admin, FORK, input.clone());
    create_source(&mut d, &mut admin);
    d.expect_error("INVALID_ARGUMENT", &mut admin, FORK, preview("source"));
    let mut missing = input.clone();
    missing["dryRun"] = json!(false);
    d.expect_error("INVALID_ARGUMENT", &mut admin, FORK, missing);
    let mut reader = cli(&mut d, "system-read");
    let mut mcp = scoped(&mut d, json!(MemoryAccess::default()));
    d.expect_error("SCOPE_DENIED", &mut mcp, FORK, input.clone());
    let denied = d.send(&mut reader, FORK, input.clone());
    assert!(denied["error"].is_object());
    pair(&d, &paths.home, 1, 2);
    let _lease = d
        .with_directory_persona(&paths.home, |p, _| {
            let psynive_core::AcquireReflection::Acquired(lease) = p.acquire_reflection_lease(
                100_000,
                std::time::Duration::from_secs(60),
                &Cancel::new(),
            )?
            else {
                panic!("expected lease")
            };
            Ok(lease)
        })
        .unwrap()
        .unwrap();
    let busy = d.send(&mut admin, FORK, input.clone());
    assert_error("CONFLICT", &busy);
    assert_eq!(busy["error"]["data"]["reason"], "PERSONA_BUSY");
    create_persona(&mut d, &mut admin, "other");
    let journal = paths.root.join(format!(
        "capture/persona/forgetting/{}.json",
        Uuid::new_v4()
    ));
    config::write_secure(&journal, b"{").unwrap();
    for _ in 0..2 {
        let blocked = d.send(&mut admin, FORK, input.clone());
        assert_error("CONFLICT", &blocked);
        assert_ne!(blocked["error"]["data"]["reason"], "PERSONA_BUSY");
    }
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    for (method, input) in [
        ("admin.persona.conversations", json!({"personaId":"other"})),
        (
            "admin.persona.memories",
            json!({"personaId":"other","kind":"notes"}),
        ),
    ] {
        let reply = d.send(
            &mut dashboard,
            DASHBOARD_ADMIN,
            json!({"schemaVersion":1,"operation":method,"input":input}),
        );
        assert_eq!(returned(method, &reply["result"])["personaId"], "other");
    }
}

#[test]
fn fork_enforces_expansion_note_and_context_limits() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    let mut input = preview("copy");
    input["additionalNotesJson"] = json!(json!(["🌌".repeat(513)]).to_string());
    d.expect_error("INVALID_ARGUMENT", &mut admin, FORK, input.clone());
    input["additionalNotesJson"] = json!(json!(vec!["🌌".repeat(512); 20]).to_string());
    let preview = d.call(&mut admin, FORK, input.clone());
    assert!(preview["contextPreview"]["notesOmitted"].as_u64().unwrap() > 0);
    input["additionalNotesJson"] = json!(json!(vec!["x"; 10001]).to_string());
    d.expect_error("INVALID_ARGUMENT", &mut admin, FORK, input.clone());
    input["additionalNotesJson"] = json!("[]");
    d.with_directory_persona(&paths.home, |p, _| {
        let text = "x".repeat(1_048_576);
        for i in 0..8 {
            p.record_background(
                &psynive_core::BeliefScope::Global,
                &text,
                Some(i),
                None,
                &Cancel::new(),
            )?;
        }
        Ok(())
    })
    .unwrap();
    d.expect_error("INVALID_ARGUMENT", &mut admin, FORK, input.clone());
    input["backgrounds"] = json!("none");
    assert_eq!(d.call(&mut admin, FORK, input)["backgroundCount"], 0);
}

#[test]
fn fork_binds_restore_epoch_and_rejects_archival_and_incomplete_sources() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    let all = d.call(
        &mut admin,
        "admin.persona.memories",
        json!({"personaId":"source","kind":"background"}),
    );
    let mut input = preview("copy");
    let private = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["scope"] == "partner")
        .unwrap();
    input["backgrounds"] = json!([private["inputId"]]);
    let plan = d.call(&mut admin, FORK, input.clone());
    assert_eq!(plan["globalBackgroundCount"], 0);
    assert_eq!(plan["privateBackgroundCount"], 1);
    let mut reordered = input.clone();
    let mut seed: Value = serde_json::from_str(input["seedJson"].as_str().unwrap()).unwrap();
    seed.sort_all_objects();
    reordered["seedJson"] = serde_json::to_string_pretty(&seed).unwrap().into();
    assert_eq!(d.call(&mut admin, FORK, reordered), plan);
    crate::worker::relay::config::advance_restore_epoch(&paths).unwrap();
    d.expect_error("CONFLICT", &mut admin, FORK, approved(input.clone(), &plan));
    config::write_secure(&paths.incomplete_journal(), b"{}").unwrap();
    d.expect_error("CONFLICT", &mut admin, FORK, input.clone());
    fs::remove_file(paths.incomplete_journal()).unwrap();
    let file = paths.root.join("personas/source/creation.v1.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    receipt["complete"] = json!(false);
    config::write_secure(&file, &serde_json::to_vec(&receipt).unwrap()).unwrap();
    d.expect_error("NOT_FOUND", &mut admin, FORK, input);
}

#[test]
fn fork_effective_follows_edited_seed_with_or_without_previous_seed_guidance() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    create_persona(&mut d, &mut admin, "undirected");
    for (source, id) in [("source", "edited"), ("undirected", "added")] {
        let mut input = preview(id);
        input["sourcePersonaId"] = json!(source);
        let plan = d.call(&mut admin, FORK, input.clone());
        assert_eq!(plan["sourceDirection"]["source"], "seed");
        assert_eq!(
            plan["targetDirection"],
            json!({"source":"seed","statement":"Guide Edited"})
        );
        d.call(&mut admin, FORK, approved(input, &plan));
        let actual = d.call(
            &mut admin,
            "admin.persona.direction.show",
            json!({"personaId":id}),
        );
        assert_eq!(actual["source"], "seed");
        assert_eq!(actual["statement"], "Guide Edited");
    }
}

#[test]
fn fork_discard_cleans_boundary_after_interrupted_publication() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    let mut input = preview("copy");
    input["workBoundary"] = json!(true);
    let plan = d.call(&mut admin, FORK, input.clone());
    d.call(&mut admin, FORK, approved(input, &plan));
    let dir = paths.root.join("personas/copy");
    let file = dir.join("creation.v1.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    receipt["complete"] = json!(false);
    config::write_secure(&file, &serde_json::to_vec(&receipt).unwrap()).unwrap();
    let before = d.config().unwrap();
    assert!(before.work_boundary("copy"));
    let method = "admin.persona.recover";
    let review = d.call(
        &mut admin,
        method,
        json!({"dryRun":true,"personaId":"copy"}),
    );
    d.call(
        &mut admin,
        method,
        json!({"dryRun":false,"personaId":"copy","discardIncompletePersonas":true,
        "expectedIncompletePersonasDigest":review["incompletePersonasDigest"]}),
    );
    let after = d.config().unwrap();
    assert_eq!(after.revision, before.revision + 1);
    assert!(!after.persona_work_boundary.contains_key("copy"));
    assert!(!dir.exists());
    assert!(!paths.incomplete_journal().exists());
    assert!(paths.root.join("personas/source").exists());
}

#[test]
fn fork_checks_seed_budget_even_when_suppressing_guidance() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_source(&mut d, &mut admin);
    let mut input = preview("copy");
    input["directionPolicy"] = json!("none");
    let mut seed = json!({"name":"Edited","profile":"x".repeat(7400),"beliefs":[]});
    input["seedJson"] = json!(seed.to_string());
    d.call(&mut admin, FORK, input.clone());
    seed["learning_direction"] = json!("g".repeat(2000));
    input["seedJson"] = json!(seed.to_string());
    let error = d.send(&mut admin, FORK, input);
    assert_error("INVALID_ARGUMENT", &error);
    assert_eq!(
        error["error"]["data"]["values"]["kind"],
        "SeedContextTooLong"
    );
}
