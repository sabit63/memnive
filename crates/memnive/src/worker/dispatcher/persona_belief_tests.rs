use super::*;

const DELETE: &str = "admin.persona.belief.delete";
const STATE: &str = "admin.persona.state";

fn preview(id: i64) -> Value {
    json!({"personaId":"mira","beliefId":id,"dryRun":true})
}

fn apply(plan: &Value) -> Value {
    json!({"personaId":"mira","beliefId":plan["beliefId"],"dryRun":false,
        "expectedStateVersion":plan["stateVersion"],"expectedPersonaGeneration":plan["personaGeneration"]})
}

fn populate(d: &mut CoreDispatcher<'_>, admin: &mut Session) {
    d.call(admin, "admin.persona.create", json!({
        "personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"Mira","profile":"profile","beliefs":["Fixed."],"revisable_beliefs":["Initial."]}).to_string()
    }));
    config::select_persona(d.paths, Some("mira"));
    pair(d, &d.paths.home, 1, 2);
    // Model the SDK's dependency graph for a consolidated belief and its
    // dependent, using a real conversation and no network generation.
    rusqlite::Connection::open(d.paths.root.join("personas/mira/persona.db"))
        .unwrap()
        .execute_batch(
            "
        INSERT INTO belief(statement,is_seed,partner_id,closed) VALUES
          ('Tea.',0,'memnive-user','archived'), ('Green tea.',0,NULL,NULL),
          ('Iced green tea.',0,'memnive-user',NULL), ('Coffee.',0,'memnive-user',NULL);
        INSERT INTO belief_trace(belief_id,trace_id,origin,stance)
          SELECT 3,trace_id,1,'support' FROM experience_trace;
        INSERT INTO belief_read(belief_id,read_id) VALUES (4,3),(5,4);
        INSERT INTO belief_replacement(belief_id,replaces_id) VALUES (3,2);
        INSERT INTO belief_exception(belief_id,rule_id) VALUES (5,4);
        ",
        )
        .unwrap();
}

#[test]
fn preview_and_apply_include_all_statements_and_audit_the_cascade() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    populate(&mut d, &mut admin);
    // Coffee is old enough for normal turn-text release to expire it. An
    // admin correction must leave it and the reviewed version alone.
    let later = 100 * 86_400_000_i64;
    pair(&d, &paths.home, later, later + 1);
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    db.execute_batch(
        "
        INSERT INTO belief_trace(belief_id,trace_id,origin,stance)
          SELECT 6,trace_id,1,'support' FROM experience_trace WHERE occurred_at = 1;
        UPDATE experience_trace SET reviewed_at = occurred_at;
    ",
    )
    .unwrap();
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let plan = d.call(&mut admin, DELETE, preview(3));
    assert_eq!(plan["dryRun"], true);
    assert_eq!(
        plan["deletedBeliefs"],
        json!([
            {"beliefId":3,"statement":"Tea.","status":"archived","scope":"partner"},
            {"beliefId":4,"statement":"Green tea.","status":"hypothesis","scope":"global"},
            {"beliefId":5,"statement":"Iced green tea.","status":"hypothesis","scope":"partner"}
        ])
    );
    for field in ["links", "replacements", "exceptions"] {
        assert_eq!(plan[field], 1);
    }
    let input = json!({"personaId":"mira"});
    assert_eq!(
        d.call(&mut admin, STATE, input.clone())["beliefs"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let revision = d.config().unwrap().revision;
    let envelope = json!({"schemaVersion":1,"operation":DELETE,"input":apply(&plan),"expectedConfigRevision":revision});
    let applied = returned(
        DELETE,
        &d.send(&mut dashboard, DASHBOARD_ADMIN, envelope)["result"],
    );
    let mut expected = plan.clone();
    expected["dryRun"] = json!(false);
    expected["stateVersion"] = json!(plan["stateVersion"].as_u64().unwrap() + 1);
    assert_eq!(applied, expected);
    let version: i64 = db
        .query_row("SELECT state_version FROM persona", [], |row| row.get(0))
        .unwrap();
    assert_eq!(applied["stateVersion"], version);
    let remaining = d.call(&mut admin, STATE, input.clone());
    assert_eq!(remaining["beliefs"].as_array().unwrap().len(), 3);
    assert_eq!(remaining["beliefs"][2]["statement"], "Coffee.");
    let history = "admin.persona.history";
    let page = returned(
        history,
        &d.send(
            &mut dashboard,
            DASHBOARD_ADMIN,
            json!({"schemaVersion":1,"operation":history,"input":input}),
        )["result"],
    );
    let event = &page["events"][0];
    assert_eq!(event["kind"], "admin");
    assert_eq!(event["version"], applied["stateVersion"]);
    assert_eq!(
        event["changes"],
        json!([{"kind":"deleteBelief","beliefId":3}])
    );
    assert_eq!(
        event["counts"],
        json!({"beliefs":3,"links":1,"replacements":1,"exceptions":1})
    );
    assert!(!event.to_string().contains("Tea."));
}

#[test]
fn stale_version_seed_unknown_and_busy_do_not_delete() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    populate(&mut d, &mut admin);
    for id in [1, 2] {
        let error = d.send(&mut admin, DELETE, preview(id));
        assert_error("INVALID_ARGUMENT", &error);
        assert_eq!(error["error"]["data"]["values"]["kind"], "SeedBelief");
    }
    d.expect_error("NOT_FOUND", &mut admin, DELETE, preview(99));
    let plan = d.call(&mut admin, DELETE, preview(3));
    let other = d.call(&mut admin, DELETE, preview(6));
    d.call(&mut admin, DELETE, apply(&other));
    d.expect_error("CONFLICT", &mut admin, DELETE, apply(&plan));
    let fresh = d.call(&mut admin, DELETE, preview(3));
    assert_eq!(plan["personaGeneration"], fresh["personaGeneration"]);
    assert_ne!(plan["stateVersion"], fresh["stateVersion"]);
    let _lease = d
        .with_directory_persona(&paths.home, |p, _| {
            let psynive_core::AcquireReflection::Acquired(lease) = p.acquire_reflection_lease(
                100_000,
                std::time::Duration::from_secs(60),
                &Cancel::new(),
            )?
            else {
                panic!("expected a learning lease")
            };
            Ok(lease)
        })
        .unwrap()
        .unwrap();
    let error = d.send(&mut admin, DELETE, apply(&fresh));
    assert_error("CONFLICT", &error);
    assert_eq!(error["error"]["data"]["reason"], "PERSONA_BUSY");
    assert_eq!(error["error"]["data"]["values"]["kind"], "PersonaBusy");
    assert_eq!(fresh, d.call(&mut admin, DELETE, preview(3)));
}

#[test]
fn recreation_rejects_same_id_and_version() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    populate(&mut d, &mut admin);
    let old = d.call(&mut admin, DELETE, preview(3));
    let delete = "admin.persona.delete";
    let plan = d.call(
        &mut admin,
        delete,
        json!({"personaId":"mira","dryRun":true}),
    );
    d.call(&mut admin, delete, json!({"personaId":"mira","dryRun":false,
        "expectedConfigRevision":plan["configRevision"],"expectedDeleteDigest":plan["deleteDigest"]}));
    populate(&mut d, &mut admin);
    let new = d.call(&mut admin, DELETE, preview(3));
    assert_eq!(old["stateVersion"], new["stateVersion"]);
    assert_ne!(old["personaGeneration"], new["personaGeneration"]);
    d.expect_error("CONFLICT", &mut admin, DELETE, apply(&old));
    assert_eq!(new, d.call(&mut admin, DELETE, preview(3)));
}

#[test]
fn restore_epoch_invalidates_an_otherwise_identical_preview() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    populate(&mut d, &mut admin);
    let old = d.call(&mut admin, DELETE, preview(3));
    relay::config::advance_restore_epoch(&paths).unwrap();
    d.expect_error("CONFLICT", &mut admin, DELETE, apply(&old));
    let new = d.call(&mut admin, DELETE, preview(3));
    assert_ne!(old["personaGeneration"], new["personaGeneration"]);
    assert_eq!(old["stateVersion"], new["stateVersion"]);
    d.call(&mut admin, DELETE, apply(&new));
}

#[test]
fn deletion_requires_local_admin_for_both_phases() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    populate(&mut d, &mut admin);
    let plan = d.call(&mut admin, DELETE, preview(3));
    let mut mcp = scoped(&mut d, json!(MemoryAccess::default()));
    let mut reader = dashboard_session(&mut d, "system-read", None);
    for input in [preview(3), apply(&plan)] {
        d.expect_error("SCOPE_DENIED", &mut mcp, DELETE, input.clone());
        d.expect_error(
            "SCOPE_DENIED",
            &mut reader,
            DASHBOARD_ADMIN,
            json!({"schemaVersion":1,"operation":DELETE,"input":input}),
        );
    }
    crate::WorkerSettings::replace(&paths, Some(&terminal_settings())).unwrap();
    for input in [preview(3), apply(&plan)] {
        d.expect_error("SCOPE_DENIED", &mut admin, DELETE, input);
    }
}
