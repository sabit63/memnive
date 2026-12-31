use super::*;
use crate::{Download, WorkerSettings, worker::relay::snapshot::archive::WorkCopy};

const DISCARD: &str = "admin.persona.discard";
const RESTORE: &str = "admin.backup.restore";

fn backup(d: &mut CoreDispatcher<'_>, admin: &mut Session) -> Value {
    let backup = d.call(
        admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"database"}),
    );
    json!({"backupId":backup["backupId"],"confirmedBackupId":backup["backupId"]})
}

fn confirm_discard(d: &CoreDispatcher<'_>, mut input: Value) -> Value {
    input["confirmedPersonaIds"] = json!(d.paths.persona_ids().unwrap());
    input["expectedConfigRevision"] = json!(d.config().unwrap().revision);
    input
}

#[test]
fn discard_rejects_changes_after_preview_before_archival() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let mut input = backup(&mut d, &mut admin);
    let plan = d.call(
        &mut admin,
        DISCARD,
        json!({"backupId":input["backupId"], "dryRun":true}),
    );
    input["confirmedPersonaIds"] = plan["discardPersonas"].clone();
    input["expectedConfigRevision"] = plan["configRevision"].clone();
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({
            "personaId":"new","dryRun":false,
            "seedJson":json!({"name":"new","profile":"New","beliefs":[]}).to_string()
        }),
    );
    let error = d.send(&mut admin, DISCARD, input.clone());
    assert_error("CONFLICT", &error);
    assert_eq!(error["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");
    input["confirmedPersonaIds"] = json!(paths.persona_ids().unwrap());
    d.expect_error("CONFLICT", &mut admin, DISCARD, input);
    assert_eq!(paths.persona_ids().unwrap(), ["mira", "new", "yuki"]);
    assert!(!paths.root.join("discarded-personas").exists());
}

fn private_turn(paths: &PlatformPaths, d: &mut CoreDispatcher<'_>, store: &Store) -> ScopeId {
    bind(paths, Some("mira"));
    stage(paths, store, "saved", "UserPromptSubmit", None);
    stage(paths, store, "saved", "Stop", None);
    d.drain_personas();
    d.current_scopes()
        .unwrap()
        .into_iter()
        .find(|s| !crate::scope_host::is_work_scope(&s.name))
        .unwrap()
        .id
}

fn has_text(file: &Path) -> bool {
    fs::read(file)
        .unwrap()
        .windows(b"private question".len())
        .any(|w| w == b"private question")
}

#[test]
fn local_bundle_verification_finishes_releases_only_in_scratch() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    private_turn(&paths, &mut d, &store);
    let persona = "personas/mira/persona.db";
    let db = rusqlite::Connection::open(paths.root.join(persona)).unwrap();
    assert_eq!(
        db.execute("UPDATE shared_turn SET text_state='releasing'", [])
            .unwrap(),
        1
    );
    drop(db);
    let mut admin = cli(&mut d, "global-admin");
    let summary = d.call(
        &mut admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"local-bundle"}),
    );
    let dir = paths
        .root
        .join("backups")
        .join(summary["backupId"].as_str().unwrap());
    assert_eq!(
        d.call(
            &mut admin,
            "admin.backup.show",
            json!({"backupId":summary["backupId"]})
        ),
        summary
    );
    assert!(has_text(&dir.join("memory.sqlite3")));
    for root in [&paths.root, &dir] {
        let copy = tempfile::tempdir().unwrap();
        let path = copy.path().join("persona.db");
        fs::copy(root.join(persona), &path).unwrap();
        let db = rusqlite::Connection::open(path).unwrap();
        let state: String = db
            .query_row("SELECT text_state FROM shared_turn", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "releasing");
    }
}

#[test]
fn persona_backup_requires_local_discard_and_never_replays_into_recreated_id() {
    let (_temp, paths) = home();
    let (mut d, store, _, access) = setup(&paths);
    private_turn(&paths, &mut d, &store);
    stage(&paths, &store, "pending", "UserPromptSubmit", None);
    stage(&paths, &store, "pending", "Stop", None);
    let mut config = d.config().unwrap();
    config.persona_learning.insert("mira".into(), true);
    config.persona_embedding.insert("mira".into(), true);
    config.persona_work_boundary.insert("mira".into(), true);
    config.persona_directories.insert(
        crate::platform::directories::match_key(&paths.home).unwrap(),
        Some("mira".into()),
    );
    config::save(&paths.root.join("config.json"), &config).unwrap();
    let mut admin = cli(&mut d, "global-admin");
    let input = backup(&mut d, &mut admin);
    let preview = json!({"backupId":input["backupId"],"dryRun":true});
    let original = paths
        .root
        .join("backups")
        .join(input["backupId"].as_str().unwrap())
        .join("memory.sqlite3");
    assert!(has_text(&original));
    for request in [input.clone(), preview.clone()] {
        d.expect_error("CONFLICT", &mut admin, RESTORE, request);
    }
    let plan = d.call(&mut admin, DISCARD, preview);
    assert_eq!(plan["discardPersonas"], json!(["mira", "yuki"]));
    assert!(plan["archivePath"].as_str().unwrap().ends_with("<uuid>"));
    assert!(!paths.root.join("discarded-personas").exists());
    assert!(d.config().unwrap().learns("mira"));
    assert!(paths.has_personas());
    assert_eq!(store.persona_keys().unwrap().count(), 1);

    let mut input = input;
    input["confirmedPersonaIds"] = plan["discardPersonas"].clone();
    input["expectedConfigRevision"] = plan["configRevision"].clone();
    let result = d.call(&mut admin, DISCARD, input);
    assert_eq!(result["status"], "restored");
    let previous = d.call(
        &mut admin,
        "admin.backup.show",
        json!({"backupId":result["preRestoreBackupId"]}),
    );
    assert_eq!(previous["format"], "local-bundle");
    assert_eq!(previous["kind"], "pre-restore");
    assert_eq!(previous["personaCount"], 2);
    let path = Path::new(result["archivePath"].as_str().unwrap());
    for name in [
        "personas/mira/persona.db",
        "personas/yuki/persona.db",
        "capture/persona/pending",
        "capture/persona-links.v1.sqlite",
    ] {
        assert!(path.join(name).exists(), "{name}");
        assert!(!paths.root.join(name).exists());
    }
    assert!(has_text(&original));
    assert!(d.config().unwrap().persona_learning.is_empty());
    assert!(d.config().unwrap().persona_embedding.is_empty());
    assert!(d.config().unwrap().persona_work_boundary.is_empty());
    assert!(d.config().unwrap().persona_directories.is_empty());
    let entry = DirectoryStore::for_home(&paths.home)
        .unwrap()
        .lookup(&paths.home)
        .unwrap()
        .unwrap();
    assert!(d.config().unwrap().persona_id.is_none());
    assert_eq!(entry.access.capture_scope, access.capture_scope);
    let mut admin = cli(&mut d, "global-admin");
    d.call(&mut admin,"admin.persona.create",json!({"personaId":"mira","dryRun":false,"seedJson":json!({"name":"mira","profile":"New","beliefs":[]}).to_string()}));
    bind(&paths, Some("mira"));
    d.recover_personas();
    // The new selection gets empty notes. No archived conversation may return.
    let bindings =
        psynive_core::SharedPersona::inspect_scope_bindings(&paths.root.join("personas/mira"))
            .unwrap();
    let [(notes, psynive_core::ScopePurpose::Notes(partner))] = bindings.as_slice() else {
        panic!("expected only the new notes binding");
    };
    assert_eq!(partner, persona::PARTNER_ID);
    assert!(work_ids(&d, Uuid::from_bytes(*notes.as_bytes())).is_empty());
    assert_eq!(
        d.current_scopes().unwrap().len(),
        d.work_scopes().unwrap().len() + 1
    );
}

#[test]
fn persona_discard_checks_backup_and_pending_forgetting_even_without_cli_preview() {
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut admin = cli(&mut d, "global-admin");
    let good = backup(&mut d, &mut admin);
    let bad = backup(&mut d, &mut admin);
    let path = paths
        .root
        .join("backups")
        .join(bad["backupId"].as_str().unwrap())
        .join("memory.sqlite3");
    fs::write(path, b"bad").unwrap();
    d.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        DISCARD,
        confirm_discard(&d, bad),
    );
    let ticket = store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope,
            originals: vec![],
            pending: Default::default(),
            saved: [("missing".to_owned(), vec!["a".repeat(64)])].into(),
        })
        .unwrap();
    // A quarantined intent could refer to work originals. With an open
    // database, archival must not bypass verification of those originals.
    let invalid = paths.root.join("capture/persona/forgetting/broken.invalid");
    fs::write(&invalid, b"broken").unwrap();
    d.expect_error(
        "CONFLICT",
        &mut admin,
        DISCARD,
        confirm_discard(&d, good.clone()),
    );
    assert!(!paths.discard_stage().exists());
    assert!(paths.has_personas());
    assert_eq!(d.config().unwrap().persona_id.as_deref(), Some("mira"));
    assert!(
        store
            .unfinished_forgetting()
            .unwrap()
            .iter()
            .any(|(id, _)| *id == ticket)
    );
    drop(d);
    fs::write(&paths.database, b"broken database").unwrap();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    d.expect_error("CONFLICT", &mut admin, RESTORE, good.clone());
    let result = d.call(&mut admin, DISCARD, confirm_discard(&d, good));
    assert_eq!(result["status"], "restored");
    assert!(
        Path::new(result["archivePath"].as_str().unwrap())
            .join("capture/persona/forgetting")
            .is_dir()
    );
    assert!(!paths.has_personas());
}

#[tokio::test]
async fn persona_discard_restarts_between_renames_and_reports_archive_on_restore_failure() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    private_turn(&paths, &mut d, &store);
    let mut admin = cli(&mut d, "global-admin");
    let input = backup(&mut d, &mut admin);
    drop(d);
    let stage = paths.discard_stage();
    ensure_private_directory(stage.parent().unwrap()).unwrap();
    ensure_private_directory(&stage).unwrap();
    fs::rename(paths.root.join("personas"), stage.join("personas")).unwrap();
    crate::Worker::start_initialized(&paths.home, None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    assert!(!stage.exists());
    let recovered = fs::read_dir(stage.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("personas/mira/persona.db").is_file())
        .unwrap();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let blocker = paths.root.join("worker-database-id.v1.json");
    fs::create_dir(&blocker).unwrap();
    let failed = d.send(&mut admin, DISCARD, confirm_discard(&d, input.clone()));
    let destination = failed["error"]["data"]["values"]["archivePath"]
        .as_str()
        .unwrap();
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains(destination)
    );
    for name in [
        "personas/mira/persona.db",
        "capture/persona-links.v1.sqlite",
    ] {
        assert!(recovered.join(name).exists());
        assert!(!Path::new(destination).join(name).exists());
    }
    fs::remove_dir(blocker).unwrap();
    let result = d.call(&mut admin, DISCARD, confirm_discard(&d, input));
    assert!(Path::new(destination).is_dir());
    assert_ne!(result["archivePath"], destination);
    assert!(Path::new(result["archivePath"].as_str().unwrap()).is_dir());
    assert_eq!(result["status"], "restored");
}

#[tokio::test]
async fn persona_discard_recovers_an_index_recreated_after_the_move() {
    let (_temp, paths) = home();
    let (mut d, store, _, access) = setup(&paths);
    private_turn(&paths, &mut d, &store);
    for event in ["UserPromptSubmit", "Stop"] {
        stage(&paths, &store, "queued", event, Some(&access));
    }

    // Reproduce a failure after moving the index but before publishing the archive.
    let pending = paths.discard_stage();
    for dir in [
        pending.parent().unwrap(),
        &pending,
        &pending.join("capture"),
    ] {
        ensure_private_directory(dir).unwrap();
    }
    bind(&paths, None);
    let index = "capture/persona-links.v1.sqlite";
    for name in ["personas", "capture/persona", index] {
        fs::rename(paths.root.join(name), pending.join(name)).unwrap();
    }
    let original = fs::read(pending.join(index)).unwrap();
    drain_work(&d, &store).unwrap();
    let recreated = fs::read(paths.root.join(index)).unwrap();
    assert_ne!(original, recreated);
    drop(d);

    crate::Worker::start_initialized(&paths.home, None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    assert!(!pending.exists());
    assert!(!paths.root.join(index).exists());
    let archive = fs::read_dir(pending.parent().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read(archive.join(index)).unwrap(), original);
    assert!(fs::read_dir(archive.join("capture")).unwrap().any(|entry| {
        let entry = entry.unwrap();
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("persona-links.v1.sqlite.")
            && fs::read(entry.path()).unwrap() == recreated
    }));
}

#[test]
fn persona_discard_invalidates_reviews_even_without_bindings_or_learning() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let dirs = DirectoryStore::for_home(&paths.home).unwrap();
    let revision = dirs.inventory().unwrap().revision;
    let config = d.config().unwrap();
    assert!(config.persona_learning.is_empty());
    assert!(config.persona_embedding.is_empty());
    assert!(config.persona_id.is_none());
    let mut admin = cli(&mut d, "global-admin");
    let request = backup(&mut d, &mut admin);
    d.call(&mut admin, DISCARD, confirm_discard(&d, request));
    assert_eq!(d.config().unwrap().revision, config.revision + 1);
    let mut admin = cli(&mut d, "global-admin");
    let seed = json!({"name":"mira","profile":"New","beliefs":[]});
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"mira","dryRun":false,"seedJson":seed.to_string()}),
    );
    assert_eq!(dirs.inventory().unwrap().revision, revision);
    d.expect_error(
        "CONFLICT",
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"mira","dryRun":false,"expectedConfigRevision":config.revision}),
    );
    d.expect_error("CONFLICT", &mut admin, "admin.persona.embedding",
        json!({"personaId":"mira","action":"on","dryRun":false,"expectedConfigRevision":config.revision}));
    d.expect_error("CONFLICT", &mut admin, "admin.persona.learning",
        json!({"personaId":"mira","action":"on","dryRun":false,"expectedConfigRevision":config.revision}));
}

#[test]
fn persona_cleanup_failure_preserves_the_live_database() {
    check_cleanup_failure(RESTORE);
}

#[test]
fn persona_cleanup_failure_prevents_discard_before_archival() {
    check_cleanup_failure(DISCARD);
}

fn check_cleanup_failure(method: &str) {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    private_turn(&paths, &mut d, &store);
    let mut admin = cli(&mut d, "global-admin");
    let request = backup(&mut d, &mut admin);
    if method == RESTORE {
        fs::remove_dir_all(paths.root.join("personas")).unwrap();
    }
    crate::worker::dispatcher::backups::CANCEL_CLEANUP.set(true);
    project(&mut d, &mut admin, "after-backup");
    let request = if method == DISCARD {
        confirm_discard(&d, request)
    } else {
        request
    };
    d.expect_error("STORAGE_UNAVAILABLE", &mut admin, method, request);
    assert!(
        d.current_scopes()
            .unwrap()
            .iter()
            .any(|s| s.name == "after-backup")
    );
    if method == DISCARD {
        assert_eq!(paths.persona_ids().unwrap(), ["mira", "yuki"]);
        assert!(!paths.root.join("discarded-personas").exists());
    }
}

#[test]
fn persona_snapshot_bytes_permissions_and_log_pairs_are_private() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    let id = private_turn(&paths, &mut d, &store);
    let mut admin = cli(&mut d, "global-admin");
    let work = project(&mut d, &mut admin, "work");
    let mut config = d.config().unwrap();
    config.scope_permissions.insert(
        id.to_string(),
        config::ScopePermission {
            log_of: Some(work.parse().unwrap()),
            ..Default::default()
        },
    );
    config::save(&paths.root.join("config.json"), &config).unwrap();
    for (method, input) in [
        ("admin.scope.list", json!({})),
        ("admin.scope.show", json!({"scopeId":work})),
        (
            "admin.scope.update",
            json!({"scopeId":work,"allowCapture":true}),
        ),
        ("admin.scope.delete.preview", json!({"scopeId":work})),
    ] {
        let response = d.send(&mut admin, method, input).to_string();
        assert!(
            !response.contains(&id.to_string()) && !response.contains("psynive-"),
            "{response}"
        );
    }
    let cancel = Cancel::new();
    let dir = crate::platform::private_stage(&paths.root).unwrap();
    let (_, permissions) = d.snapshot(Some(dir.path()), &cancel).unwrap();
    assert!(
        !String::from_utf8(permissions)
            .unwrap()
            .contains(&id.to_string())
    );
    let server = dir.path().join("backup");
    assert!(!has_text(&server));
    let core = d.core().unwrap();
    let copy = WorkCopy::new(core, dir.path(), &cancel).unwrap();
    assert_eq!(copy.core.pending_scope_deletions(&cancel).unwrap(), 0);
    let upload = dir.path().join("upload");
    fs::remove_file(server).unwrap();
    let archive = copy.pack_upload(dir.path(), None, b"{}", &cancel).unwrap();
    crate::worker::relay::snapshot::archive::unpack(dir.path(), &upload, &archive, &cancel)
        .unwrap();
    assert!(!has_text(&upload));
    assert_eq!(
        core.export_memories(id, 10, None, &cancel)
            .unwrap()
            .memories
            .len(),
        2
    );
}

#[tokio::test]
async fn online_terminal_refuses_download_and_persona_commands() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let online = terminal_settings();
    for preview in [true, false] {
        let result = if preview {
            Download::preview(&paths, &online, Cancel::new()).await
        } else {
            Download::plan(&paths, &online, Cancel::new()).await
        };
        assert!(result.err().unwrap().to_string().contains("--no-download"));
    }
    bind(&paths, Some("mira"));
    WorkerSettings::replace(&paths, Some(&online)).unwrap();
    let status = crate::platform::persona::resolve(&paths, &paths.home).unwrap();
    assert_eq!(status.reason, crate::platform::persona::Reason::Remote);
    assert_eq!(status.selected.as_deref(), Some("mira"));
    assert_eq!(status.effective(), None);
    for (method, input) in [
        (
            "admin.persona.select",
            json!({"personaId":"mira","dryRun":true}),
        ),
        ("admin.persona.inventory", json!({})),
        ("admin.persona.usage.show", json!({"personaId":"mira"})),
        (
            "admin.persona.usage.intervals",
            json!({"bounds":["1970-01-01T00:00:00Z","1970-01-01T00:00:01Z"]}),
        ),
        ("admin.persona.export", json!({"personaId":"mira"})),
        (
            "admin.persona.embedding",
            json!({"personaId":"mira","action":"on","dryRun":true}),
        ),
        (
            "admin.persona.inspect",
            json!({"personaId":"mira","query":"private"}),
        ),
        (
            "admin.persona.select",
            json!({"personaId":null,"dryRun":true}),
        ),
        (
            "admin.persona.create",
            json!({"personaId":"new","dryRun":false,"seedJson":"{}"}),
        ),
        (
            "admin.persona.delete",
            json!({"personaId":"mira","dryRun":true}),
        ),
        ("admin.persona.recover", json!({"dryRun":true})),
        (DISCARD, json!({"backupId":Uuid::now_v7(),"dryRun":true})),
    ] {
        d.expect_error("SCOPE_DENIED", &mut admin, method, input);
    }
}

#[test]
fn persona_export_requires_a_complete_database_and_no_pending_archive() {
    const METHOD: &str = "admin.persona.export";
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let input = json!({"personaId":"mira"});
    d.expect_error(
        "NOT_FOUND",
        &mut admin,
        METHOD,
        json!({"personaId":"absent"}),
    );
    let db = paths.root.join("personas/yuki/persona.db");
    fs::remove_file(&db).unwrap();
    d.expect_error("NOT_FOUND", &mut admin, METHOD, json!({"personaId":"yuki"}));
    assert!(!db.exists());

    // Even a small template can exceed the frame once the request id is echoed.
    let mut rpc = request(METHOD, input.clone(), Uuid::now_v7());
    rpc["id"] = json!("");
    let response = admin.receive(&rpc, &mut d).unwrap();
    assert_eq!(returned(METHOD, &response)["backgroundCount"], 0);
    let room = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES - response.to_string().len();
    rpc["id"] = json!("x".repeat(room + 1));
    assert!(memnive_protocol::frame::encode_frame(&rpc).is_ok());
    let rejected = admin.receive(&rpc, &mut d).unwrap();
    assert_error("PAYLOAD_TOO_LARGE", &rejected);
    assert!(rejected.get("result").is_none());
    let stage = paths.discard_stage();
    ensure_private_directory(stage.parent().unwrap()).unwrap();
    ensure_private_directory(&stage).unwrap();
    d.expect_error("CONFLICT", &mut admin, METHOD, input);
}

#[test]
fn persona_sdk_error_text_reaches_neither_rpc_nor_logs() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    rusqlite::Connection::open(paths.root.join("personas/mira/persona.db"))
        .unwrap()
        .pragma_update(None, "user_version", 987654321)
        .unwrap();
    let error = d.send(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"mira","dryRun":true}),
    );
    assert_error("INTERNAL", &error);
    let log = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap_or_default();
    assert!(log.contains("Persona SDK: schema"), "{log}");
    assert!(!error.to_string().contains("Persona SDK"));
    for text in [error.to_string(), log] {
        assert!(
            !text.contains("unsupported persona schema") && !text.contains("987654321"),
            "{text}"
        );
    }
}

#[test]
fn persona_scopes_are_removed_from_unsanitized_incoming_databases() {
    use crate::worker::relay::{config::DATABASE_ID, snapshot::Incoming};
    let (_source, source) = home();
    let (mut d, store, _, _) = setup(&source);
    let private = private_turn(&source, &mut d, &store);
    let (_server, server) = home();
    let mut receiver = open(&server);
    let dir = Arc::new(crate::platform::private_stage(&server.root).unwrap());
    let cancel = Cancel::new();
    d.core()
        .unwrap()
        .backup(dir.path().join("backup"), &cancel)
        .unwrap();
    let database = Uuid::new_v4();
    config::write_secure(
        &server.root.join(DATABASE_ID),
        json!(database).to_string().as_bytes(),
    )
    .unwrap();
    use memnive_protocol::relay::SnapshotReply;
    let incoming = || Incoming {
        dir: dir.clone(),
        permissions: json!({(private.to_string()):{"allowGeneration":true}}),
        database,
        next: Uuid::new_v4(),
        target: None,
    };
    let blocked = server.root.join("personas");
    fs::write(&blocked, b"cannot inspect").unwrap();
    assert!(matches!(
        receiver.accept_database(incoming(), &cancel).unwrap(),
        SnapshotReply::Occupied
    ));
    fs::remove_file(&blocked).unwrap();
    let persona = blocked.join("mira");
    fs::create_dir_all(&persona).unwrap();
    fs::write(persona.join("persona.db"), []).unwrap();
    server.check_serve().unwrap();
    assert!(matches!(
        receiver.accept_database(incoming(), &cancel).unwrap(),
        SnapshotReply::Occupied
    ));
    fs::remove_dir_all(blocked).unwrap();
    assert!(matches!(
        receiver.accept_database(incoming(), &cancel).unwrap(),
        SnapshotReply::Restored
    ));
    let work = receiver.work_scopes().unwrap();
    assert!(!work.is_empty());
    assert_eq!(receiver.current_scopes().unwrap().len(), work.len());
    assert!(
        !receiver
            .config()
            .unwrap()
            .scope_permissions
            .contains_key(&private.to_string())
    );
}

#[test]
fn discard_retires_a_lost_persona_only_after_work_forgetting() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let input = backup(&mut d, &mut admin);
    bind(&paths, Some("mira"));
    let Action::Context(request) = stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant))
    else {
        panic!("missing prompt");
    };
    stage(&paths, &store, "pair", "Stop", None);
    drain_work(&d, &store).unwrap();
    d.drain_personas();
    let originals = work_ids(&d, scope);
    assert_eq!(originals.len(), 1);
    let ticket = store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope,
            originals: originals.clone(),
            pending: Default::default(),
            saved: [("mira".into(), vec![request.key])].into(),
        })
        .unwrap();
    fs::rename(paths.root.join("personas/mira"), paths.root.join("lost")).unwrap();
    let db = rusqlite::Connection::open(&paths.database).unwrap();
    db.execute_batch("CREATE TRIGGER interrupt BEFORE DELETE ON memory_input BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    d.expect_error(
        "INTERNAL",
        &mut admin,
        DISCARD,
        confirm_discard(&d, input.clone()),
    );
    assert_eq!(work_ids(&d, scope), originals);
    assert!(!paths.discard_stage().exists());
    db.execute_batch("DROP TRIGGER interrupt").unwrap();
    drop(db);
    // Discard retries the work deletion itself, even when an unverified
    // ticket still prevents archival.
    let invalid = paths.root.join("capture/persona/forgetting/broken.invalid");
    fs::write(&invalid, b"broken").unwrap();
    d.expect_error(
        "CONFLICT",
        &mut admin,
        DISCARD,
        confirm_discard(&d, input.clone()),
    );
    assert!(work_ids(&d, scope).is_empty());
    assert!(
        store.unfinished_forgetting().unwrap()[0]
            .1
            .originals
            .is_empty()
    );
    fs::remove_file(invalid).unwrap();
    d.drain_personas();
    assert_eq!(store.pending_persona_forgets().unwrap(), 1);
    assert!(Store::refuse_pending_forgets(&paths).is_err());
    let snapshot = crate::platform::private_stage(&paths.root).unwrap();
    assert!(d.snapshot(Some(snapshot.path()), &Cancel::new()).is_err());
    d.expect_error("CONFLICT", &mut admin, RESTORE, input.clone());
    let result = d.call(&mut admin, DISCARD, confirm_discard(&d, input));
    assert_eq!(result["status"], "restored");
    assert!(
        Path::new(result["archivePath"].as_str().unwrap())
            .join(format!("capture/persona/forgetting/{ticket}.json"))
            .is_file()
    );
    assert!(!paths.has_personas());
    Store::refuse_pending_forgets(&paths).unwrap();
}

#[test]
fn background_scopes_and_text_stay_out_of_transfers_and_discarded_database() {
    let (_temp, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    project(&mut d, &mut admin, "work");
    d.call(&mut admin, "admin.persona.create", json!({
        "personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"mira","profile":"Evening","beliefs":[]}).to_string(),
        "backgroundsJson":json!([{"text":"private question archive"},
            {"text":"private question character sheet","partner_id":"memnive-user"}]).to_string()
    }));
    let private: Vec<_> = d
        .current_scopes()
        .unwrap()
        .into_iter()
        .filter(|s| !crate::scope_host::is_work_scope(&s.name))
        .collect();
    assert_eq!(private.len(), 2);
    let clean = |path: &Path| {
        assert!(!has_text(path), "{path:?}");
        let db =
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        for scope in &private {
            let n: i64 = db
                .query_row(
                    "SELECT count(*) FROM scope WHERE scope_id=? OR name=?",
                    (&scope.id, &scope.name),
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0);
        }
    };
    let cancel = Cancel::new();
    let dir = crate::platform::private_stage(&paths.root).unwrap();
    let (_, permissions) = d.snapshot(Some(dir.path()), &cancel).unwrap();
    let permissions = String::from_utf8(permissions).unwrap();
    for scope in &private {
        assert!(!permissions.contains(&scope.id.to_string()));
    }
    let server = dir.path().join("backup");
    clean(&server);
    fs::remove_file(server).unwrap();
    let copy = WorkCopy::new(d.core().unwrap(), dir.path(), &cancel).unwrap();
    let archive = copy.pack_upload(dir.path(), None, b"{}", &cancel).unwrap();
    let upload = dir.path().join("upload");
    crate::worker::relay::snapshot::archive::unpack(dir.path(), &upload, &archive, &cancel)
        .unwrap();
    clean(&upload);
    let input = backup(&mut d, &mut admin);
    assert!(has_text(
        &paths
            .root
            .join("backups")
            .join(input["backupId"].as_str().unwrap())
            .join("memory.sqlite3")
    ));
    let result = d.call(&mut admin, DISCARD, confirm_discard(&d, input));
    assert_eq!(result["status"], "restored");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while d.core().unwrap().pending_scope_deletions(&cancel).unwrap() != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "persona cleanup timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    drop(d);
    clean(&paths.database);
}

fn confirm_bundle(plan: &Value) -> Value {
    let id = &plan["backup"]["backupId"];
    json!({"backupId":id,"confirmedBackupId":id,"expectedConfigRevision":plan["configRevision"],
        "confirmedManifestDigest":plan["manifestDigest"]})
}

#[test]
fn unknown_http_ticket_is_unsupplied_before_restore_and_conflicts_afterwards() {
    use crate::worker::relay::config::restore_epoch;
    let (_temp, paths) = home();
    let (mut d, _, _, access) = setup(&paths);
    let mut input = persona_hello(&paths);
    input["memoryAccess"] = json!(access);
    input["personaSelection"] = json!(PersonaSelection::Explicit("mira".into()));
    let (mut session, _) = hello(&mut d, input.clone());
    let mut admin = cli(&mut d, "global-admin");
    let bundle = d.call(
        &mut admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"local-bundle"}),
    );
    let pair = json!({
        "session":"a".repeat(64), "turn":"b".repeat(64), "fingerprint":"c".repeat(64),
        "prompt":"hello", "reply":"world", "contextTicket":Uuid::new_v4()
    });
    assert!(restore_epoch(&paths).unwrap().0.is_none());
    assert_eq!(
        d.call(&mut session, "persona.http-turn", pair.clone())["contextSupplied"],
        false
    );

    let plan = d.call(
        &mut admin,
        RESTORE,
        json!({"backupId":bundle["backupId"], "dryRun":true}),
    );
    d.call(&mut admin, RESTORE, confirm_bundle(&plan));
    assert!(restore_epoch(&paths).unwrap().0.is_some());
    let (mut session, _) = hello(&mut d, input);
    let error = d.send(&mut session, "persona.http-turn", pair);
    assert_error("CONFLICT", &error);
    assert_eq!(
        error["error"]["message"],
        "Persona context is unknown or expired after restore. Request memory_persona_context again"
    );
}

#[test]
fn local_bundle_restores_private_turn_scope_and_pending_queue_together() {
    use crate::worker::relay::config::restore_epoch;
    let (_temp, paths) = home();
    let (mut d, store, log, grant) = setup(&paths);
    let scope = private_turn(&paths, &mut d, &store);
    let scope = Uuid::from_bytes(*scope.as_bytes());
    let notes = d.initialize_persona("mira").unwrap();
    let yuki = d.initialize_persona("yuki").unwrap();
    let issue = || {
        store
            .issue_remote_turn(
                &"a".repeat(64),
                "mira",
                notes,
                restore_epoch(&paths).unwrap(),
                "session",
                std::time::Instant::now() + std::time::Duration::from_secs(5),
            )
            .unwrap()
            .unwrap()
    };
    let mut ticket = issue();
    for event in ["UserPromptSubmit", "Stop"] {
        stage(&paths, &store, "linked", event, Some(&grant));
    }
    drain_work(&d, &store).unwrap();
    d.drain_personas();
    let ids = work_ids(&d, log);
    let links = store.persona_turns(log, &ids).unwrap();
    assert!(!links.is_empty());
    let originals = work_ids(&d, scope);
    assert!(!originals.is_empty());
    stage(&paths, &store, "pending", "UserPromptSubmit", None);
    stage(&paths, &store, "pending", "Stop", None);
    let config_path = paths.root.join("config.json");
    let mut saved = d.config().unwrap();
    saved.persona_learning.insert("mira".into(), true);
    saved.persona_embedding.insert("yuki".into(), true);
    saved.persona_work_boundary.insert("mira".into(), true);
    config::save(&config_path, &saved).unwrap();
    assert!(!saved.scope_permissions.is_empty());
    let mut admin = cli(&mut d, "global-admin");
    let bundle = d.call(&mut admin, "admin.backup.create", json!({"kind":"manual"}));
    assert_eq!(bundle["format"], "local-bundle");
    assert_eq!(bundle["personaCount"], 2);
    let id = &bundle["backupId"];
    let preview = json!({"backupId":id,"dryRun":true});
    d.expect_error("INVALID_ARGUMENT", &mut admin, DISCARD, preview.clone());
    d.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        DISCARD,
        confirm_discard(&d, json!({"backupId":id,"confirmedBackupId":id})),
    );
    d.drain_personas();
    assert_eq!(store.persona_keys().unwrap().count(), 0);
    assert!(work_ids(&d, scope).len() > originals.len());
    index(&paths).execute("DELETE FROM originals", []).unwrap();
    assert!(store.persona_turns(log, &ids).unwrap().is_empty());
    bind(&paths, Some("yuki"));
    let mut changed = d.config().unwrap();
    changed.scope_permissions.clear();
    changed.persona_learning.clear();
    changed.persona_embedding.clear();
    changed.persona_work_boundary.clear();
    config::save(&config_path, &changed).unwrap();
    d.publish_capture();
    assert!(!store.allows_capture("archive"));
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"later","dryRun":false,
        "seedJson":json!({"name":"later","profile":"Later","beliefs":[]}).to_string()}),
    );
    let plan = d.call(&mut admin, RESTORE, preview.clone());
    assert_eq!(plan["currentPersonas"], json!(["later", "mira", "yuki"]));
    assert_eq!(plan["currentPersonaId"], "yuki");
    assert_eq!(plan["restoredPersonas"], json!(["mira", "yuki"]));
    assert_eq!(plan["restoredPersonaId"], "mira");
    assert_eq!(plan["restoredLearning"], json!(["mira"]));
    assert_eq!(plan["restoredEmbedding"], json!(["yuki"]));
    assert_eq!(plan["restoredWorkBoundary"], json!(["mira"]));
    assert_eq!(plan["notices"][0]["code"], "FORGOTTEN_MEMORIES_RETURN");
    let confirmed = confirm_bundle(&plan);
    for (key, value) in [
        ("confirmedBackupId", json!(Uuid::now_v7())),
        (
            "expectedConfigRevision",
            json!(plan["configRevision"].as_i64().unwrap() + 1),
        ),
        ("confirmedManifestDigest", json!("0".repeat(64))),
    ] {
        let mut wrong = confirmed.clone();
        wrong[key] = value;
        d.expect_error("CONFLICT", &mut admin, RESTORE, wrong);
    }
    d.expect_error(
        "CONFLICT",
        &mut admin,
        RESTORE,
        json!({"backupId":id,"confirmedBackupId":id}),
    );
    assert_eq!(fs::read_dir(paths.root.join("backups")).unwrap().count(), 1);
    let mut epoch = restore_epoch(&paths).unwrap();
    for attempt in 0..2 {
        let plan = d.call(&mut admin, RESTORE, preview.clone());
        let restored = d.call(&mut admin, RESTORE, confirm_bundle(&plan));
        assert_eq!(restored["status"], "restored");
        let previous = d.call(
            &mut admin,
            "admin.backup.show",
            json!({"backupId":restored["preRestoreBackupId"]}),
        );
        assert_eq!(previous["format"], "local-bundle");
        assert_eq!(previous["kind"], "pre-restore");
        assert_eq!(previous["personaCount"], if attempt == 0 { 3 } else { 2 });
        let next = restore_epoch(&paths).unwrap();
        assert_ne!(next.0, epoch.0);
        assert!(store.stale_ticket(next, &ticket).unwrap());
        epoch = next;
        ticket = issue();
        assert!(!store.stale_ticket(epoch, &ticket).unwrap());
        d.expect_error("CONFLICT", &mut admin, RESTORE, confirmed.clone());
        assert_eq!(paths.persona_ids().unwrap(), ["mira", "yuki"]);
        assert_eq!(d.initialize_persona("yuki").unwrap(), yuki);
        let settings = d.config().unwrap();
        assert_eq!(settings.scope_permissions, saved.scope_permissions);
        assert!(settings.learns("mira") && settings.embeds("yuki"));
        assert_eq!(settings.persona_work_boundary, saved.persona_work_boundary);
        assert_eq!(settings.persona_id.as_deref(), Some("mira"));
        assert!(store.allows_capture("archive"));
        assert_eq!(store.persona_turns(log, &ids).unwrap(), links);
        assert_eq!(work_ids(&d, scope), originals);
        assert_eq!(store.persona_keys().unwrap().count(), 1);
        d.drain_personas();
        assert_eq!(store.persona_keys().unwrap().count(), 0);
        assert!(work_ids(&d, scope).len() > originals.len());
    }
}

#[test]
fn bundle_restore_normalizes_capture_epochs_without_restart() {
    use memnive_protocol::relay::{CaptureReply, CaptureRequest};
    for server in [true, false] {
        let (_temp, paths) = home();
        let (mut d, store, log, _) = setup(&paths);
        let mut admin = cli(&mut d, "global-admin");
        let mut config = d.config().unwrap();
        let original = (!server).then(Uuid::now_v7);
        config
            .scope_permissions
            .get_mut(&log.to_string())
            .unwrap()
            .capture_epoch = original;
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let bundle = d.call(
            &mut admin,
            "admin.backup.create",
            json!({"kind":"manual","format":"local-bundle"}),
        );
        let _lease = server.then(|| serve(&mut d));
        let plan = d.call(
            &mut admin,
            RESTORE,
            json!({"backupId":bundle["backupId"],"dryRun":true}),
        );
        d.call(&mut admin, RESTORE, confirm_bundle(&plan));
        let epoch = d.config().unwrap().scope_permissions[&log.to_string()].capture_epoch;
        let epoch = epoch.expect("both modes persist the restored capture epoch");
        if let Some(original) = original {
            assert_eq!(epoch, original);
        }
        let policy = store.policy().unwrap();
        assert_eq!(policy.scopes[0].scope.id, log);
        assert_eq!(policy.scopes[0].scope.epoch, epoch.to_string());
        if server {
            let (_signal, peer) = terminal_peer();
            let reply = d
                .dispatch_capture(
                    &peer,
                    CaptureRequest::Policy,
                    None,
                    std::time::Instant::now(),
                    &mut None,
                )
                .unwrap();
            let CaptureReply::Policy { scopes, .. } = reply else {
                panic!("missing policy")
            };
            assert_eq!(scopes[0].epoch, policy.scopes[0].scope.epoch);
            assert!(scopes[0].allow_capture);
        }
    }
}

#[test]
fn pre_restore_database_records_and_removes_bound_persona_scopes() {
    use crate::worker::dispatcher::backups::Replacement;

    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    let private = private_turn(&paths, &mut d, &store);
    drop(d);
    let id = Replacement::backup_local(&paths, &Cancel::new())
        .unwrap()
        .unwrap();
    fs::remove_dir_all(paths.root.join("personas")).unwrap();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    project(&mut d, &mut admin, "after-backup");
    let revision = d.config().unwrap().revision;
    crate::worker::dispatcher::backups::CANCEL_CLEANUP.set(true);
    d.expect_error(
        "STORAGE_UNAVAILABLE",
        &mut admin,
        RESTORE,
        json!({"backupId":id,"confirmedBackupId":id}),
    );
    assert_eq!(d.config().unwrap().revision, revision);
    assert!(
        d.current_scopes()
            .unwrap()
            .iter()
            .any(|s| s.name == "after-backup")
    );
    let result = d.call(
        &mut admin,
        RESTORE,
        json!({"backupId":id,"confirmedBackupId":id}),
    );
    assert_eq!(result["status"], "restored");
    assert!(
        !d.current_scopes()
            .unwrap()
            .iter()
            .any(|scope| scope.id == private)
    );
}

#[test]
fn legacy_reserved_work_scope_survives_preview_and_restore() {
    let (_temp, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let name = "psynive-0123456789abcdef0123456789abcdef";
    let id = d
        .core()
        .unwrap()
        .create_scope(name, &[], &[], &Cancel::new())
        .unwrap();
    let request = backup(&mut d, &mut admin);
    project(&mut d, &mut admin, "after-backup");
    let preview = d.call(
        &mut admin,
        RESTORE,
        json!({"backupId":request["backupId"],"dryRun":true}),
    );
    assert_eq!(preview["status"], "planned");
    assert!(
        d.current_scopes()
            .unwrap()
            .iter()
            .any(|s| s.name == "after-backup")
    );
    let restored = d.call(&mut admin, RESTORE, request);
    assert_eq!(restored["status"], "restored");
    let scopes = d.current_scopes().unwrap();
    assert!(scopes.iter().any(|s| s.id == id && s.name == name));
    assert!(!scopes.iter().any(|s| s.name == "after-backup"));

    let previous = restored["preRestoreBackupId"].as_str().unwrap();
    assert!(
        paths
            .root
            .join("backups")
            .join(previous)
            .join("scope-permissions.v1.json")
            .is_file()
    );
    let mut admin = cli(&mut d, "global-admin");
    let preview = d.call(
        &mut admin,
        RESTORE,
        json!({"backupId":previous,"dryRun":true}),
    );
    assert_eq!(preview["status"], "planned");
    let restored = d.call(
        &mut admin,
        RESTORE,
        json!({"backupId":previous,"confirmedBackupId":previous}),
    );
    assert_eq!(restored["status"], "restored");
    let scopes = d.current_scopes().unwrap();
    assert!(scopes.iter().any(|s| s.id == id && s.name == name));
    assert!(scopes.iter().any(|s| s.name == "after-backup"));
}
