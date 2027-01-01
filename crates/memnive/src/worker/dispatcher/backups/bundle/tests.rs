use super::*;
use crate::{
    capture::persona_links::{ForgetIntent, HttpReceipt},
    keys::MemoryKeyStore,
    platform::{PlatformPaths, config},
    worker::{
        dispatcher::tests::{call, cli},
        relay,
        storage::Storage,
    },
};
use std::path::PathBuf;

const CREATE: &str = "admin.backup.create";
const LIST: &str = "admin.backup.list";
const SHOW: &str = "admin.backup.show";
const DELETE: &str = "admin.backup.delete";
const RESTORE: &str = "admin.backup.restore";

#[test]
fn missing_persona_binding_invalidates_only_the_bundle() {
    let missing = || psynive_core::Error::Memory(memnive_core::Error::UnknownScope);
    let error = persona_error(missing());
    assert_eq!(error.code, "INVALID_ARGUMENT");
    assert_eq!(error.message, "Missing persona Scope binding");
    assert_eq!(DispatchError::from(missing()).code, "INTERNAL");
}

#[test]
fn bundle_and_persona_sqlite_errors_share_classification_without_leaking_data() {
    use rusqlite::ffi;

    for (code, expected) in [
        (ffi::SQLITE_BUSY, "CONFLICT"),
        (ffi::SQLITE_LOCKED, "CONFLICT"),
        (ffi::SQLITE_CORRUPT, "INVALID_ARGUMENT"),
        (ffi::SQLITE_NOTADB, "INVALID_ARGUMENT"),
        (ffi::SQLITE_MISMATCH, "INVALID_ARGUMENT"),
        (ffi::SQLITE_CONSTRAINT, "INVALID_ARGUMENT"),
        (ffi::SQLITE_ERROR, "INVALID_ARGUMENT"),
        (ffi::SQLITE_IOERR, "INTERNAL"),
        (ffi::SQLITE_FULL, "INTERNAL"),
        (ffi::SQLITE_NOMEM, "INTERNAL"),
    ] {
        let failure =
            || rusqlite::Error::SqliteFailure(ffi::Error::new(code), Some("private data".into()));
        for error in [
            sqlite(&failure()),
            persona_error(psynive_core::Error::Sqlite(failure())),
        ] {
            assert_eq!(error.code, expected, "SQLite code {code}");
            assert_eq!(error.log_cause.is_some(), expected == "INTERNAL");
            assert!(!format!("{error:?}").contains("private data"));
            if expected == "CONFLICT" {
                assert_eq!(error.message, "SQLite database is busy");
            }
        }
    }
}

#[test]
fn persona_sqlite_decode_errors_invalidate_the_snapshot_without_leaking_data() {
    use rusqlite::{Error, types::Type};

    let utf8 = String::from_utf8(vec![0xff]).unwrap_err().utf8_error();
    for failure in [
        Error::FromSqlConversionFailure(0, Type::Text, "private data".into()),
        Error::InvalidColumnType(0, "private data".into(), Type::Blob),
        Error::InvalidColumnIndex(1),
        Error::InvalidColumnName("private data".into()),
        Error::QueryReturnedNoRows,
        Error::Utf8Error(0, utf8),
    ] {
        let error = persona_error(psynive_core::Error::Sqlite(failure));
        assert_eq!(error.code, "INVALID_ARGUMENT");
        assert_eq!(error.message, "Cannot snapshot or validate SQLite database");
        assert!(error.log_cause.is_none());
    }

    let error = sqlite(&Error::InvalidParameterName("private data".into()));
    assert_eq!(error.code, "INTERNAL");
    assert_eq!(error.log_cause.as_deref(), Some("SQLite operation failed"));
}

pub(super) fn home() -> (tempfile::TempDir, PlatformPaths) {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    (home, paths)
}

fn create_persona(d: &CoreDispatcher<'_>, id: &str) {
    d.create_persona(&json!({"personaId":id,"dryRun":false,
        "seedJson":json!({"name":id,"profile":"Profile","beliefs":[]}).to_string()}))
        .unwrap();
}

fn request() -> Value {
    json!({"kind":"manual","format":"local-bundle"})
}

fn create(d: &mut CoreDispatcher<'_>) -> (Value, PathBuf) {
    let summary = d.backups(CREATE, &request(), false).unwrap();
    let dir = d
        .paths
        .root
        .join("backups")
        .join(summary["backupId"].as_str().unwrap());
    (summary, dir)
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn wal(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        CREATE TABLE wal_probe(n INTEGER); INSERT INTO wal_probe VALUES (42);",
    )
    .unwrap();
    assert!(
        fs::metadata(format!("{}-wal", path.display()))
            .unwrap()
            .len()
            > 32
    );
    db
}

#[test]
fn bundle_rejects_future_persona_links_schema() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let store = Store::local(&paths).unwrap();
    let lock = store.lock().unwrap();
    let path = paths.root.join(LINKS);
    platform::open_private_file(&path, true).unwrap();
    Connection::open(path)
        .unwrap()
        .pragma_update(None, "user_version", 3)
        .unwrap();
    drop(lock);
    let error = d.backups(CREATE, &request(), false).unwrap_err();
    assert_eq!(error.code, "INVALID_ARGUMENT");
}

#[test]
fn persona_creation_removes_only_its_temporary_files_before_bundle_backup() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    let dir = paths.root.join("personas/mira");
    let receipt = dir.join("creation.v1.json");
    {
        let _queue = Store::local(&paths).unwrap().lock().unwrap();
        create_persona(&d, "mira");
    }
    let mut state = read(&receipt);
    state["complete"] = json!(false);
    write_json(&receipt, &state).unwrap();
    let orphan = dir.join(".creation.v1.json.123.0123456789abcdef.tmp");
    let unknown = dir.join(".creation.v1.json.123.extra.tmp");
    for path in [&orphan, &unknown] {
        write_json(path, &state).unwrap();
    }
    create_persona(&d, "mira");
    assert!(!orphan.exists());
    assert!(unknown.is_file());
    assert!(d.backups(CREATE, &request(), false).is_err());
    fs::remove_file(unknown).unwrap();
    write_json(&orphan, &state).unwrap();
    let (_, bundle) = create(&mut d);
    assert!(!orphan.exists());
    assert!(bundle.join("personas/mira/creation.v1.json").is_file());
}

#[test]
fn bundle_promotes_urgent_forget_before_scanning_the_persona_tree() {
    use crate::{
        capture::{Content, Record},
        host::Host,
    };
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    config::select_persona(&paths, Some("mira"));
    let store = Store::local(&paths).unwrap();
    platform::ensure_private_directory(&paths.bundle_replacement()).unwrap();
    store
        .enqueue(
            Host::ClaudeCode.permission_source(),
            &json!({}),
            &Record {
                source: Host::ClaudeCode.source().into(),
                session: "chat".into(),
                turn: "one".into(),
                directory: paths.home.to_str().unwrap().into(),
                body: Content::ForgetTurn,
            },
        )
        .unwrap();
    fs::remove_dir(paths.bundle_replacement()).unwrap();
    let urgent = paths.root.join("capture/forget-urgent");
    let temporary = urgent.join(".capture-inflight.tmp");
    fs::write(&temporary, b"partial").unwrap();
    store.cleanup_on_startup().unwrap();
    assert_eq!(fs::read_dir(&urgent).unwrap().count(), 2);
    let (_, bundle) = create(&mut d);
    assert!(temporary.exists());
    assert_eq!(fs::read_dir(urgent).unwrap().count(), 1);
    assert!(!bundle.join("capture/forget-urgent").exists());
    assert_eq!(
        fs::read_dir(bundle.join("capture/persona/forgotten"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn online_snapshots_keep_uncheckpointed_rows_receipts_and_unselected_personas() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    for id in ["mira", "yuki"] {
        create_persona(&d, id);
    }
    let notes = d.initialize_persona("mira").unwrap();
    let mut settings = d.config().unwrap();
    settings.persona_id = Some("mira".into());
    settings.persona_embedding.insert("mira".into(), true);
    settings.persona_learning.insert("mira".into(), true);
    config::save(&paths.root.join("config.json"), &settings).unwrap();
    let store = Store::local(&paths).unwrap();
    store
        .record_http_receipt(
            &"b".repeat(64),
            &HttpReceipt {
                fingerprint: "f".repeat(64),
                occurred_at: 42,
                context_supplied: false,
                captured: true,
            },
        )
        .unwrap();
    let intent = store
        .begin_forgetting(&ForgetIntent {
            scope: notes,
            originals: vec![Uuid::now_v7()],
            pending: BTreeMap::new(),
            saved: BTreeMap::new(),
        })
        .unwrap();
    let pending = format!("capture/persona/pending/{}.json", "a".repeat(64));
    let linking = format!(
        "capture/persona-linking/{}-{}.json",
        Uuid::now_v7(),
        Uuid::now_v7()
    );
    for name in [&pending, &linking] {
        let path = paths.root.join(name);
        platform::ensure_private_directory(path.parent().unwrap()).unwrap();
        write_json(&path, &json!({"preserve":true})).unwrap();
    }
    let db = "personas/mira/persona.db";
    let _persona = wal(&paths.root.join(db));
    let _links = wal(&paths.root.join(LINKS));
    let (summary, dir) = create(&mut d);
    assert_eq!(summary["personaCount"], 2);
    assert_eq!(summary["mayContainOriginals"], true);
    assert_eq!(summary["includesScopePermissions"], true);
    let manifest = read(&dir.join(INVENTORY));
    assert_eq!(manifest["schemaVersion"], 2);
    assert_eq!(manifest["personas"][0]["notesScopeId"], json!(notes));
    assert_eq!(
        manifest["personas"][1],
        json!({"id":"yuki","notesScopeId":null,"scopeBindings":[]})
    );
    assert_eq!(
        d.core().unwrap().list_scopes(&Cancel::new()).unwrap().len(),
        1
    );
    let config = read(&dir.join(CONFIG));
    assert_eq!(config["personaId"], "mira");
    assert_eq!(config["personaEmbedding"]["mira"], true);
    assert_eq!(config["personaLearning"]["mira"], true);
    for name in [
        "personas/mira/creation.v1.json",
        "personas/yuki/creation.v1.json",
        &pending,
        &linking,
        &format!("{}/{intent}.json", layout::FORGETTING),
    ] {
        assert_eq!(
            fs::read(dir.join(name)).unwrap(),
            fs::read(paths.root.join(name)).unwrap()
        );
    }
    let input = json!({"backupId":summary["backupId"]});
    assert_eq!(d.backups(SHOW, &input, false).unwrap(), summary);
    assert_eq!(d.backups(SHOW, &input, false).unwrap(), summary);
    for entry in manifest["files"].as_array().unwrap() {
        let data = fs::read(dir.join(entry["path"].as_str().unwrap())).unwrap();
        assert_eq!(entry["sha256"], crate::encoding::sha256_hex(&data));
        assert_eq!(entry["bytes"], data.len());
    }
    for name in [db, LINKS] {
        let copy = paths.root.join("probe.sqlite");
        fs::copy(dir.join(name), &copy).unwrap();
        let check = Connection::open(&copy).unwrap();
        assert_eq!(
            check
                .query_row("SELECT n FROM wal_probe", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            42
        );
        drop(check);
        fs::remove_file(copy).unwrap();
    }
}

#[test]
fn mixed_backups_are_paginated_and_peers_only_see_database_backups() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let v1 = d
        .backups(CREATE, &json!({"kind":"manual","format":"database"}), false)
        .unwrap();
    assert_eq!(v1["format"], "database");
    assert_eq!(v1["personaCount"], 0);
    create_persona(&d, "mira");
    let (v2, dir) = create(&mut d);
    assert_eq!(v2["personaCount"], 1);
    let inventory = read(&dir.join(INVENTORY));
    assert!(
        inventory["absent"]
            .as_array()
            .unwrap()
            .contains(&json!(LINKS))
    );
    let input = json!({"backupId":v2["backupId"]});
    let preview = json!({"backupId":v2["backupId"],"dryRun":true});
    assert_eq!(d.backups(RESTORE, &preview, false).unwrap()["backup"], v2);
    assert!(d.discard_and_restore(&preview).is_err());
    let page = d.backups(LIST, &json!({"limit":1}), false).unwrap();
    assert_eq!(page["items"], json!([v2]));
    let next = d
        .backups(LIST, &json!({"cursor":page["nextCursor"]}), false)
        .unwrap();
    assert_eq!(next, json!({"items":[v1]}));
    let (_signal, revoked) = tokio::sync::watch::channel(());
    d.context = relay::Context::Peer(
        memnive_protocol::relay::Environment {
            id: Uuid::now_v7().to_string(),
            name: "terminal".into(),
            os: "Linux".into(),
            os_version: "6".into(),
        },
        revoked,
    );
    let hello = d
        .open_session(&json!({"connectionKind":"global-admin","client":{"kind":"cli"}}))
        .unwrap();
    d.context = relay::Context::Local;
    for (method, params) in [
        (CREATE, request()),
        (SHOW, input.clone()),
        (RESTORE, preview),
        (RESTORE, restore_input(&d, &v2)),
        (
            "admin.persona.discard",
            json!({"backupId":v2["backupId"],"dryRun":true}),
        ),
        (DELETE, input.clone()),
    ] {
        assert_eq!(
            d.operation(method, &params, &json!(1), &hello, &Value::Null)
                .unwrap_err()
                .code,
            "SCOPE_DENIED"
        );
    }
    let remote = d
        .operation(LIST, &json!({"limit":1}), &json!(1), &hello, &Value::Null)
        .unwrap();
    assert_eq!(remote["value"], json!({"items":[v1]}));
    let legacy = d
        .operation(
            CREATE,
            &json!({"kind":"manual"}),
            &json!(1),
            &hello,
            &Value::Null,
        )
        .unwrap();
    assert_eq!(legacy["value"]["format"], "database");
    for summary in [v1, v2, legacy["value"].clone()] {
        let id = json!({"backupId":summary["backupId"]});
        assert_eq!(d.backups(SHOW, &id, false).unwrap(), summary);
        assert_eq!(d.backups(DELETE, &id, false).unwrap()["status"], "removed");
    }
    assert!(!dir.exists());
    assert_eq!(
        d.backups(LIST, &json!({}), false).unwrap(),
        json!({"items":[]})
    );
}

#[test]
fn corrupt_bundles_cannot_downgrade_or_escape_the_inventory() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let (summary, dir) = create(&mut d);
    let input = json!({"backupId":summary["backupId"]});
    let path = dir.join(INVENTORY);
    let original = read(&path);
    let (_other, other_paths) = home();
    let other = CoreDispatcher::new(&other_paths, Storage::open(&other_paths));
    assert!(BackupV2::authenticate(&other, &fs::read(&path).unwrap(), original.clone()).is_err());
    let mut changed = original.clone();
    changed["applicationVersion"] = json!("tampered");
    write_json(&path, &changed).unwrap();
    assert!(d.backups(SHOW, &input, false).is_err());
    let key = d.key(FINGERPRINT_KEY).unwrap();
    for name in [
        "../memory.sqlite3",
        "/memory.sqlite3",
        "capture/unknown",
        DATABASE,
    ] {
        // Sign malformed paths too, so the path checks run independently of the MAC.
        let mut manifest: BackupV2 = serde_json::from_value(original.clone()).unwrap();
        manifest.files[1].path = name.into();
        manifest.sign(&key).unwrap();
        write_json(&path, &manifest).unwrap();
        assert!(d.backups(SHOW, &input, false).is_err(), "{name}");
    }
    write_json(&path, &original).unwrap();
    let config = dir.join(CONFIG);
    let data = fs::read(&config).unwrap();
    let mut corrupt = data.clone();
    corrupt[0] ^= 1;
    fs::write(&config, &corrupt).unwrap();
    let error = d.backups(SHOW, &input, false).unwrap_err();
    assert!(error.message.contains("SHA-256"), "{error:?}");
    let error = d
        .backups(RESTORE, &restore_input(&d, &summary), false)
        .unwrap_err();
    assert!(error.message.contains("SHA-256"), "{error:?}");
    assert!(!paths.bundle_replacement().exists());
    assert!(d.jobs.cancel_token().is_some());
    fs::write(&config, &data).unwrap();
    assert_eq!(d.backups(SHOW, &input, false).unwrap(), summary);
    let extra = dir.join("capture/unknown");
    write_json(&extra, &json!({})).unwrap();
    assert!(d.backups(SHOW, &input, false).is_err());
    fs::remove_file(extra).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = paths.root.join("outside");
        fs::rename(&config, &outside).unwrap();
        symlink(&outside, &config).unwrap();
        assert!(d.backups(SHOW, &input, false).is_err());
        symlink(&paths.root, dir.join("capture/persona")).unwrap();
    }
    let v1 = d
        .backups(CREATE, &json!({"kind":"manual","format":"database"}), false)
        .unwrap();
    let v1_dir = paths
        .root
        .join("backups")
        .join(v1["backupId"].as_str().unwrap());
    let mut disguised = read(&v1_dir.join(INVENTORY));
    disguised["schemaVersion"] = json!(2);
    write_json(&v1_dir.join(INVENTORY), &disguised).unwrap();
    assert!(
        d.backups(SHOW, &json!({"backupId":v1["backupId"]}), false)
            .is_err()
    );
    assert!(
        d.backups(
            RESTORE,
            &json!({"backupId":v1["backupId"],"dryRun":true}),
            false
        )
        .is_err()
    );
    fs::write(&path, b"{").unwrap();
    assert_eq!(
        d.backups(LIST, &json!({}), false).unwrap()["items"][1]["status"],
        "corrupt"
    );
    assert!(d.backups(DELETE, &input, true).is_err());
    d.backups(DELETE, &input, false).unwrap();
    assert!(!dir.exists());
    #[cfg(unix)]
    assert_eq!(fs::read(paths.root.join("outside")).unwrap(), data);
}

#[test]
fn incomplete_state_never_publishes_or_leaves_jobs_paused() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    let mut rejected = || {
        assert!(d.backups(CREATE, &json!({"kind":"manual"}), false).is_err());
        assert!(d.jobs.cancel_token().is_some());
        assert_eq!(fs::read_dir(paths.root.join("backups")).unwrap().count(), 0);
        let store = Store::local(&paths).unwrap();
        let _lock = store.lock().unwrap();
    };
    let receipt = paths.root.join("personas/mira/creation.v1.json");
    let complete = read(&receipt);
    let mut unfinished = complete.clone();
    unfinished["complete"] = json!(false);
    write_json(&receipt, &unfinished).unwrap();
    rejected();
    fs::remove_file(&receipt).unwrap();
    rejected();
    write_json(&receipt, &complete).unwrap();
    platform::ensure_private_directory(&paths.root.join("capture/persona")).unwrap();
    let queue = paths.root.join(layout::FORGETTING);
    platform::ensure_private_directory(&queue).unwrap();
    for ext in ["json", "invalid"] {
        let intent = queue.join(format!("{}.{ext}", Uuid::new_v4()));
        write_json(&intent, &json!({"invalid":true})).unwrap();
        rejected();
        fs::remove_file(intent).unwrap();
    }
    let pending = paths.root.join("capture/remote-save-pending.v1.json");
    write_json(&pending, &json!({})).unwrap();
    rejected();
    fs::remove_file(pending).unwrap();
    fs::create_dir_all(paths.discard_stage()).unwrap();
    rejected();
    fs::remove_dir(paths.discard_stage()).unwrap();
    let (summary, _) = create(&mut d);
    assert_eq!(summary["format"], "local-bundle");
}

#[test]
fn inconsistent_foreign_keys_and_duplicate_bindings_fail_before_publication() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    d.initialize_persona("mira").unwrap();
    create_persona(&d, "yuki");
    let mira = paths.root.join("personas/mira/persona.db");
    let yuki = paths.root.join("personas/yuki/persona.db");
    fs::copy(&mira, &yuki).unwrap();
    let err = d.backups(CREATE, &request(), false).unwrap_err();
    assert!(err.message.contains("duplicate"), "{err:?}");
    fs::remove_dir_all(yuki.parent().unwrap()).unwrap();
    let db = Connection::open(mira).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=OFF; CREATE TABLE parent(id INTEGER PRIMARY KEY);
        CREATE TABLE child(id INTEGER REFERENCES parent(id)); INSERT INTO child VALUES(1);",
    )
    .unwrap();
    let err = d.backups(CREATE, &request(), false).unwrap_err();
    assert!(err.message.contains("Inconsistent SQLite"), "{err:?}");
    assert_eq!(fs::read_dir(paths.root.join("backups")).unwrap().count(), 0);
}

fn restore_input(d: &CoreDispatcher<'_>, summary: &Value) -> Value {
    let id = &summary["backupId"];
    let manifest = d
        .paths
        .root
        .join("backups")
        .join(id.as_str().unwrap())
        .join(INVENTORY);
    json!({"backupId":id,"confirmedBackupId":id,
        "confirmedManifestDigest":crate::encoding::sha256_hex(fs::read(manifest).unwrap()),
        "expectedConfigRevision":d.config().unwrap().revision})
}

fn discard_input(d: &mut CoreDispatcher<'_>, id: &Value) -> Value {
    let plan = d
        .discard_and_restore(&json!({"backupId":id,"dryRun":true}))
        .unwrap();
    json!({"backupId":id,"confirmedBackupId":id,
        "expectedConfigRevision":plan["configRevision"],"confirmedPersonaIds":plan["discardPersonas"]})
}

fn damage_persona(paths: &PlatformPaths, damage: &str) -> Option<PathBuf> {
    let persona = paths.root.join("personas/mira");
    let db = persona.join("persona.db");
    match damage {
        "unfinished" => {
            let path = persona.join("creation.v1.json");
            let mut state = read(&path);
            state["complete"] = json!(false);
            write_json(&path, &state).unwrap();
            Some(path)
        }
        "corrupt" => {
            fs::write(&db, b"broken persona").unwrap();
            Some(db)
        }
        "schema" => {
            Connection::open(&db)
                .unwrap()
                .pragma_update(None, "user_version", 987654321)
                .unwrap();
            Some(db)
        }
        "missing_table" => {
            Connection::open(&db)
                .unwrap()
                .execute("DROP TABLE shared_material", [])
                .unwrap();
            Some(db)
        }
        "extra" => {
            let path = paths.root.join("personas/.DS_Store");
            fs::write(&path, b"metadata").unwrap();
            Some(path)
        }
        "orphan" => {
            fs::remove_dir_all(persona).unwrap();
            None
        }
        _ => unreachable!(),
    }
}

#[test]
fn damaged_personas_are_archived_before_restore_or_discard() {
    for format in ["local-bundle", "database"] {
        for damage in [
            "unfinished",
            "corrupt",
            "schema",
            "missing_table",
            "extra",
            "orphan",
        ] {
            let (_home, paths) = home();
            let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
            let backup = d
                .backups(CREATE, &json!({"kind":"manual","format":format}), false)
                .unwrap();
            let id = &backup["backupId"];
            create_persona(&d, "mira");
            d.initialize_persona("mira").unwrap();
            let before =
                (format == "local-bundle" && damage == "extra").then(|| restore_input(&d, &backup));
            let marker = damage_persona(&paths, damage);
            assert!(d.backups(CREATE, &request(), false).is_err());
            let original = marker.as_ref().map(|path| fs::read(path).unwrap());
            let (method, result) = if format == "database" {
                let input = discard_input(&mut d, id);
                (
                    "admin.persona.discard",
                    d.discard_and_restore(&input).unwrap(),
                )
            } else {
                let preview = d.backups(RESTORE, &json!({"backupId":id,"dryRun":true}), false);
                if damage == "extra" {
                    assert_eq!(preview.unwrap()["currentPersonas"], json!(["mira"]));
                    assert!(paths.root.join("personas/.DS_Store").is_file());
                    // Restore with a confirmation obtained before the extra entry appeared.
                    (
                        RESTORE,
                        d.backups(RESTORE, &before.unwrap(), false).unwrap(),
                    )
                } else {
                    let plan = preview.unwrap();
                    let input = json!({"backupId":id,"confirmedBackupId":id,
                    "expectedConfigRevision":plan["configRevision"],"confirmedManifestDigest":plan["manifestDigest"]});
                    (RESTORE, d.backups(RESTORE, &input, false).unwrap())
                }
            };
            assert!(memnive_protocol::contract::operation_output(
                method, &result
            ));
            assert_eq!(result["status"], "restored", "{format} {damage}");
            let archive = if format == "database" {
                let previous = d
                    .backups(
                        SHOW,
                        &json!({"backupId":result["preRestoreBackupId"]}),
                        false,
                    )
                    .unwrap();
                assert_eq!(previous["format"], "database");
                assert_eq!(previous["kind"], "pre-restore");
                Path::new(result["archivePath"].as_str().unwrap())
            } else {
                assert!(result.get("preRestoreBackupId").is_none());
                assert_eq!(result["notices"][0]["code"], "DAMAGED_PERSONAS_PRESERVED");
                let aside = Path::new(result["notices"][0]["values"]["path"].as_str().unwrap());
                assert!(aside.join(DATABASE).is_file());
                aside
            };
            if let Some(path) = marker {
                let archived = archive.join(path.strip_prefix(&paths.root).unwrap());
                assert_eq!(fs::read(archived).unwrap(), original.unwrap());
                assert!(!path.exists());
            }
            assert!(paths.persona_ids().unwrap().is_empty());
            assert!(d.current_scopes().unwrap().is_empty());
            assert!(!paths.bundle_replacement().exists());
            assert!(d.jobs.cancel_token().is_some());
        }
    }
}

#[test]
fn discard_resumes_pending_archive_in_the_same_worker() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let backup = d
        .backups(CREATE, &json!({"kind":"manual","format":"database"}), false)
        .unwrap();
    let id = &backup["backupId"];
    create_persona(&d, "mira");
    d.initialize_persona("mira").unwrap();
    let pending = paths.discard_stage();
    platform::ensure_private_directory(pending.parent().unwrap()).unwrap();
    platform::ensure_private_directory(&pending).unwrap();
    fs::rename(paths.root.join("personas"), pending.join("personas")).unwrap();
    let input = discard_input(&mut d, id);
    let result = d.discard_and_restore(&input).unwrap();
    assert_eq!(result["status"], "restored");
    assert!(!pending.exists());
    assert!(
        Path::new(result["archivePath"].as_str().unwrap())
            .join("personas/mira/persona.db")
            .is_file()
    );
}

#[test]
fn show_checks_hashes_but_only_restore_validates_the_database() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let (summary, dir) = create(&mut d);
    let path = dir.join(INVENTORY);
    let mut manifest: BackupV2 = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let file = manifest
        .files
        .iter_mut()
        .find(|f| f.path == DATABASE)
        .unwrap();
    let bytes = vec![0xff; file.bytes as usize];
    fs::write(dir.join(DATABASE), &bytes).unwrap();
    let input = json!({"backupId":summary["backupId"]});
    assert!(d.backups(SHOW, &input, false).is_err());
    file.sha256 = crate::encoding::sha256_hex(&bytes);
    manifest.sign(&d.key(FINGERPRINT_KEY).unwrap()).unwrap();
    write_json(&path, &manifest).unwrap();
    assert_eq!(d.backups(SHOW, &input, false).unwrap(), summary);
    for input in [
        json!({"backupId":summary["backupId"], "dryRun":true}),
        restore_input(&d, &summary),
    ] {
        assert!(d.backups(RESTORE, &input, false).is_err());
        assert!(!paths.bundle_replacement().exists());
    }
}

#[test]
fn restore_preview_lists_saved_work_permissions_with_staged_names() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    let notes = d.initialize_persona("mira").unwrap();
    let core = d.core().unwrap();
    let work = core.create_scope("work", &[], &[], &d.cancel).unwrap();
    let docs = core.create_scope("docs", &[], &[], &d.cancel).unwrap();
    let missing = "00000000-0000-4000-8000-000000000001";
    let mut config = d.config().unwrap();
    for (id, allow_generation, allow_embedding) in [
        (notes.to_string(), true, true),
        (work.to_string(), true, false),
        (docs.to_string(), true, true),
        (missing.to_owned(), false, true),
    ] {
        config.scope_permissions.insert(
            id,
            ScopePermission {
                allow_generation,
                allow_embedding,
                ..Default::default()
            },
        );
    }
    let path = paths.root.join("config.json");
    config::save(&path, &config).unwrap();
    let (summary, _) = create(&mut d);
    d.core()
        .unwrap()
        .update_scope(
            work,
            &memnive_core::ScopeUpdate {
                name: Some("renamed".into()),
                ..Default::default()
            },
            &d.cancel,
        )
        .unwrap();
    config.scope_permissions.clear();
    config::save(&path, &config).unwrap();

    let input = json!({"backupId":summary["backupId"],"dryRun":true});
    let plan = d.backups(RESTORE, &input, false).unwrap();
    assert!(memnive_protocol::contract::operation_output(RESTORE, &plan));
    assert_eq!(plan["restoredScopeGeneration"], json!(["docs", "work"]));
    assert_eq!(plan["restoredScopeEmbedding"], json!([missing, "docs"]));
    assert!(d.config().unwrap().scope_permissions.is_empty());
}

#[test]
fn bundle_round_trips_offline_directory_pins_without_local_personas() {
    use crate::platform::directories::match_key;

    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let path = paths.root.join("config.json");
    let mut config = d.config().unwrap();
    config.persona_directories = BTreeMap::from([
        (match_key(&paths.home).unwrap(), Some("server-only".into())),
        (match_key(&paths.root).unwrap(), None),
    ]);
    config::save(&path, &config).unwrap();
    let (summary, dir) = create(&mut d);
    assert_eq!(summary["personaCount"], 0);
    assert_eq!(
        read(&dir.join(CONFIG))["personaDirectories"],
        json!(config.persona_directories)
    );
    let input = json!({"backupId":summary["backupId"]});
    assert_eq!(d.backups(SHOW, &input, false).unwrap(), summary);

    let pins = std::mem::take(&mut config.persona_directories);
    config.revision += 1;
    config::save(&path, &config).unwrap();
    let preview = json!({"backupId":summary["backupId"],"dryRun":true});
    assert_eq!(
        d.backups(RESTORE, &preview, false).unwrap()["backup"],
        summary
    );
    assert!(d.config().unwrap().persona_directories.is_empty());
    let restored = d
        .backups(RESTORE, &restore_input(&d, &summary), false)
        .unwrap();
    assert_eq!(restored["status"], "restored");
    assert_eq!(d.config().unwrap().persona_directories, pins);
}

#[test]
fn bundle_rejects_missing_home_default_and_malformed_directory_id() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let (summary, dir) = create(&mut d);
    let path = dir.join(CONFIG);
    let original = read(&path);
    let key = crate::platform::directories::match_key(&paths.home).unwrap();
    let layout = Layout::scan(&dir, false).unwrap();
    for (field, value, message) in [
        ("personaId", json!("missing"), "Selected persona is missing"),
        (
            "personaDirectories",
            json!({&key:"bad id"}),
            "Invalid directory persona ID",
        ),
    ] {
        let mut config = original.clone();
        config[field] = value;
        write_json(&path, &config).unwrap();
        let error = verify_copy(&dir, &layout, &d).err().unwrap();
        assert_eq!(error.code, "INVALID_ARGUMENT");
        assert_eq!(error.message, message);

        // Keep the inventory valid so restore reaches the persona checks.
        let inventory = dir.join(INVENTORY);
        let mut manifest: BackupV2 = serde_json::from_value(read(&inventory)).unwrap();
        let file = manifest
            .files
            .iter_mut()
            .find(|f| f.path == CONFIG)
            .unwrap();
        (file.bytes, file.sha256) = digest(&path, &d.cancel).unwrap();
        manifest.bytes = manifest.files.iter().map(|f| f.bytes).sum();
        manifest.sign(&d.key(FINGERPRINT_KEY).unwrap()).unwrap();
        write_json(&inventory, &manifest).unwrap();
        for input in [
            json!({"backupId":summary["backupId"],"dryRun":true}),
            restore_input(&d, &summary),
        ] {
            let error = d.backups(RESTORE, &input, false).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT");
            assert_eq!(error.message, message);
        }
    }
}

#[test]
fn restore_preserves_persona_scopes_and_rotates_home_identities() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    let notes = d.initialize_persona("mira").unwrap();
    let mut config = d.config().unwrap();
    config.persona_id = Some("mira".into());
    config.persona_learning.insert("mira".into(), true);
    config.persona_embedding.insert("mira".into(), true);
    config.persona_directories.insert(
        crate::platform::directories::match_key(&paths.home).unwrap(),
        Some("mira".into()),
    );
    let config_path = paths.root.join("config.json");
    config::save(&config_path, &config).unwrap();
    let mut admin = cli(&mut d, "global-admin");
    let icon = call(
        &mut d,
        &mut admin,
        "admin.persona.icon.update",
        json!({"personaId":"mira","icon":crate::worker::tests::icon(128)}),
    );
    let (summary, _) = create(&mut d);
    call(
        &mut d,
        &mut admin,
        "admin.persona.icon.update",
        json!({"personaId":"mira","icon":null}),
    );
    create_persona(&d, "yuki");
    d.initialize_persona("yuki").unwrap();
    let mut current = d.config().unwrap();
    current.persona_id = Some("yuki".into());
    current.persona_learning.clear();
    current.persona_embedding.clear();
    current.persona_directories.clear();
    current.wait_hours = Some(4);
    current.persona_full_context_interval = Some(3);
    current.revision = 21;
    config::save(&config_path, &current).unwrap();
    let old_id = Uuid::new_v4();
    let old_epoch = Uuid::new_v4();
    write_json(&paths.root.join(relay::config::DATABASE_ID), &old_id).unwrap();
    write_json(&paths.root.join(relay::config::RESTORE_EPOCH), &old_epoch).unwrap();
    let vector_epoch = d.work.lock().vector_epoch;
    let result = d
        .backups(RESTORE, &restore_input(&d, &summary), false)
        .unwrap();
    assert!(memnive_protocol::contract::operation_output(
        RESTORE, &result
    ));
    assert_eq!(result["status"], "restored");
    assert_ne!(d.work.lock().vector_epoch, vector_epoch);
    let previous = d
        .backups(
            SHOW,
            &json!({"backupId":result["preRestoreBackupId"]}),
            false,
        )
        .unwrap();
    assert_eq!(previous["format"], "local-bundle");
    assert_eq!(previous["kind"], "pre-restore");
    assert_eq!(previous["personaCount"], 2);
    assert_eq!(paths.persona_ids().unwrap(), ["mira"]);
    let scopes = d.core().unwrap().list_scopes(&Cancel::new()).unwrap();
    assert_eq!(scopes.len(), 1);
    assert_eq!(scopes[0].id.as_bytes(), notes.as_bytes());
    assert_eq!(d.initialize_persona("mira").unwrap(), notes);
    let mut admin = cli(&mut d, "global-admin");
    let inventory = call(&mut d, &mut admin, "admin.persona.inventory", json!({}));
    assert!(icon["icon"].is_string());
    assert_eq!(inventory["personas"][0]["icon"], icon["icon"]);
    config.wait_hours = Some(4);
    config.persona_full_context_interval = Some(3);
    config.revision = 22;
    assert_eq!(d.config().unwrap().value(), config.value());
    assert_ne!(relay::config::database_id(&paths).unwrap(), old_id);
    let epoch = relay::config::restore_epoch(&paths).unwrap().0.unwrap();
    assert_ne!(epoch, old_epoch);
    assert!(d.jobs.cancel_token().is_some());
    assert!(!paths.bundle_replacement().exists());
    d.backups(RESTORE, &restore_input(&d, &previous), false)
        .unwrap();
    assert_eq!(paths.persona_ids().unwrap(), ["mira", "yuki"]);
    assert_ne!(
        relay::config::restore_epoch(&paths).unwrap().0.unwrap(),
        epoch
    );
}

#[test]
fn interrupted_restore_rolls_back_capture_starts_for_both_formats() {
    use crate::platform::{capture_since::INTERRUPT_RESTORE, directories::DirectoryStore};
    use memnive_protocol::access::MemoryAccess;
    for bundle in [false, true] {
        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let core = d.core().unwrap();
        let main = core.create_scope("work", &[], &[], &d.cancel).unwrap();
        let log = core.create_scope("journal", &[], &[], &d.cancel).unwrap();
        let mut settings = d.config().unwrap();
        settings.scope_permissions.insert(
            log.to_string(),
            ScopePermission {
                log_of: Some(main),
                allow_capture: true,
                ..Default::default()
            },
        );
        let config = paths.root.join("config.json");
        config::save(&config, &settings).unwrap();
        let input = if bundle {
            let (summary, _) = create(&mut d);
            restore_input(&d, &summary)
        } else {
            let saved =
                super::super::backup_with_permissions(core, &paths, &d.cancel, &settings).unwrap();
            json!({"backupId":saved.backup_id,"confirmedBackupId":saved.backup_id})
        };
        settings.scope_permissions.clear();
        config::save(&config, &settings).unwrap();
        let file = ".claude/settings.json";
        write_json(&paths.root.join("integrations.v1.json"), &json!({
            "schemaVersion":1,"records":[{
                "integrationId":Uuid::now_v7(),"adapterId":"claude-code","adapterVersion":"1",
                "adapterApiVersion":1,"host":"claude_code","hostVersion":"1","target":"user",
                "components":["hook"],"createdAt":"2026-11-12T00:00:00Z",
                "managed":{"hook":{"locator":format!("user:{file}"),"path":paths.home.join(file),
                    "fileExisted":false,"managedContentSha256":"a".repeat(64)}}
            }]
        })).unwrap();
        let access = MemoryAccess {
            read_scopes: vec!["journal".into()],
            capture_scope: Some("journal".into()),
            ..Default::default()
        };
        DirectoryStore::for_home(&paths.home)
            .unwrap()
            .upsert(None, &paths.home, true, &access)
            .unwrap();
        let starts = paths.root.join("capture-since.v1.json");
        INTERRUPT_RESTORE.set(true);
        assert!(d.backups(RESTORE, &input, false).is_err());
        assert!(!INTERRUPT_RESTORE.get());
        assert!(!starts.exists());
        assert!(d.config().unwrap().scope_permissions.is_empty());
        assert!(!d.replacement_recovery_pending());
        assert_eq!(
            d.backups(RESTORE, &input, false).unwrap()["status"],
            "restored"
        );
        assert_eq!(read(&starts)["entries"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn bundle_restore_after_commit_reports_cleanup_without_losing_the_pre_restore_backup() {
    // The commit marker, pending journal removal and scratch directory removal.
    for step in 0..3 {
        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let (summary, _) = create(&mut d);
        create_persona(&d, "later");
        let mut admin = cli(&mut d, "global-admin");
        let input = restore_input(&d, &summary);
        replacement::interrupt_after_commit(step);
        let result = call(&mut d, &mut admin, RESTORE, input);
        assert_eq!(result["status"], "restored");
        let logs = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap();
        assert!(logs.contains("simulated crash"), "{logs}");
        if step == 0 {
            assert!(result.get("notices").is_none());
            assert!(!paths.bundle_replacement().exists());
            assert!(logs.contains("BUNDLE_INSTALL_AFTER_COMMIT"));
            assert!(!logs.contains("BUNDLE_RESTORE_PENDING_ARCHIVE"));
            assert!(!logs.contains("BUNDLE_CLEANUP_PENDING"));
            assert!(d.jobs.cancel_token().is_some());
        } else {
            assert_eq!(
                result["notices"],
                json!([{"code":"BUNDLE_CLEANUP_PENDING","values":{}}])
            );
            assert!(logs.contains("BUNDLE_CLEANUP_PENDING"));
            assert_eq!(paths.bundle_replacement().exists(), step == 1);
        }
        let previous = result["preRestoreBackupId"].as_str().unwrap();
        drop(d);
        Store::recover_switch(&paths).unwrap();
        assert!(paths.persona_ids().unwrap().is_empty());
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let backup = d
            .backups(SHOW, &json!({"backupId":previous}), false)
            .unwrap();
        assert_eq!(backup["kind"], "pre-restore");
        assert_eq!(backup["personaCount"], 1);
    }
}

#[test]
fn bundle_restore_archives_unavailable_database_and_retires_incomplete_journal_only_on_commit() {
    for interrupt_archive in [false, true] {
        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        create_persona(&d, "mira");
        let (summary, _) = create(&mut d);
        let pending = paths.incomplete_journal();
        platform::ensure_private_directory(pending.parent().unwrap()).unwrap();
        let archive_id = Uuid::now_v7();
        let namespace = paths.root.join("discarded-personas").join("incomplete");
        let archive = namespace.join(archive_id.to_string());
        if interrupt_archive {
            write_json(&pending, &json!({"old":true})).unwrap();
        } else {
            platform::ensure_private_directory(&namespace).unwrap();
            platform::ensure_private_directory(&archive).unwrap();
            write_json(&pending, &json!({"archiveId":archive_id, "targets":{}})).unwrap();
        }
        let input = restore_input(&d, &summary);
        assert!(d.backups(RESTORE, &input, false).is_err());
        drop(d);
        Connection::open(&paths.database)
            .unwrap()
            .execute_batch("DELETE FROM core_state")
            .unwrap();
        let storage = Storage::open(&paths);
        assert!(matches!(storage, Storage::Unavailable { kind: "Corrupt" }));
        let mut d = CoreDispatcher::new(&paths, storage);
        let mut admin = cli(&mut d, "global-admin");
        if interrupt_archive {
            replacement::interrupt_after_commit(1);
        }
        let result = call(&mut d, &mut admin, RESTORE, input);
        assert_eq!(result["status"], "restored");
        assert_eq!(result["notices"][0]["code"], "DAMAGED_DATABASE_PRESERVED");
        if interrupt_archive {
            assert_eq!(
                result["notices"][1],
                json!({"code":"BUNDLE_CLEANUP_PENDING","values":{}})
            );
            Store::recover_switch(&paths).unwrap();
        } else {
            assert_eq!(
                result["notices"][1],
                json!({
                    "code":"INCOMPLETE_PERSONAS_PRESERVED",
                    "values":{"path":archive.display().to_string()}
                })
            );
            assert!(archive.is_dir());
        }
        assert!(!pending.exists());
        assert_eq!(paths.persona_ids().unwrap(), ["mira"]);
    }
}

#[test]
fn unavailable_database_is_preserved_raw_including_sidecars_and_personas() {
    for kind in ["Corrupt", "StaleWal", "NotCoreDatabase", "SchemaMismatch"] {
        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        create_persona(&d, "mira");
        d.initialize_persona("mira").unwrap();
        let (summary, _) = create(&mut d);
        create_persona(&d, "later");
        drop(d);
        let wal = paths.database.with_file_name("memory.sqlite3-wal");
        match kind {
            "Corrupt" => Connection::open(&paths.database)
                .unwrap()
                .execute_batch("DELETE FROM core_state")
                .unwrap(),
            "StaleWal" => {
                fs::remove_file(&paths.database).unwrap();
                fs::write(&wal, b"orphan WAL").unwrap();
            }
            "NotCoreDatabase" => fs::write(&paths.database, b"foreign database").unwrap(),
            _ => Connection::open(&paths.database)
                .unwrap()
                .pragma_update(None, "user_version", 0)
                .unwrap(),
        }
        let pending = "capture/remote-save-pending.v1.json";
        if kind == "Corrupt" {
            Store::local(&paths)
                .unwrap()
                .stage_remote_save(&crate::capture::RemoteSave {
                    receipt: crate::capture::RemoteDelivery {
                        device: Uuid::new_v4().to_string(),
                        delivery: Uuid::now_v7().to_string(),
                        scope: Uuid::now_v7().to_string(),
                        persona_turn: None,
                    },
                    environment: Uuid::now_v7(),
                    conversation: Uuid::now_v7(),
                    dedupe_key: "pending".into(),
                    time_zone: "UTC".into(),
                    speaker: "user".into(),
                    body: "old generation".into(),
                    occurred_at: 42,
                    source: "test".into(),
                })
                .unwrap();
        }
        let raw_pending = fs::read(paths.root.join(pending)).ok();
        let storage = Storage::open(&paths);
        assert!(matches!(storage, Storage::Unavailable {kind: k} if k == kind));
        let mut d = CoreDispatcher::new(&paths, storage);
        let later = "personas/later/persona.db";
        let persona = fs::read(paths.root.join(later)).unwrap();
        let raw_db = fs::read(&paths.database).ok();
        let raw_policy = fs::read(paths.root.join("capture/policy.json")).unwrap();
        fs::write(
            paths.root.join("capture/persona-links.v1.sqlite-wal"),
            b"links",
        )
        .unwrap();
        let result = d
            .backups(RESTORE, &restore_input(&d, &summary), false)
            .unwrap();
        assert!(memnive_protocol::contract::operation_output(
            RESTORE, &result
        ));
        assert!(result.get("preRestoreBackupId").is_none());
        let archive = Path::new(result["notices"][0]["values"]["path"].as_str().unwrap());
        assert_eq!(fs::read(archive.join(DATABASE)).ok(), raw_db);
        assert_eq!(fs::read(archive.join(pending)).ok(), raw_pending);
        assert!(!paths.root.join(pending).exists());
        assert!(d.pending_delivery.is_none());
        if kind == "StaleWal" {
            assert_eq!(
                fs::read(archive.join("memory.sqlite3-wal")).unwrap(),
                b"orphan WAL"
            );
        }
        assert_eq!(fs::read(archive.join(later)).unwrap(), persona);
        assert_eq!(
            fs::read(archive.join("capture/policy.json")).unwrap(),
            raw_policy
        );
        assert_eq!(
            fs::read(archive.join("capture/persona-links.v1.sqlite-wal")).unwrap(),
            b"links"
        );
        assert_eq!(paths.persona_ids().unwrap(), ["mira"]);
        assert!(d.core().is_ok());
        assert!(d.jobs.cancel_token().is_some());
        assert!(!paths.bundle_replacement().exists());
    }
}

#[test]
fn busy_newer_and_pending_databases_block_bundle_preview_and_restore() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let (summary, _) = create(&mut d);
    drop(d);
    let original = fs::read(&paths.database).unwrap();
    let pending = paths.database.with_file_name("restore-pending.json");
    for kind in ["InUse", "NewerDatabase", "RestorePending", "file"] {
        let storage = match kind {
            "RestorePending" => Storage::RestorePending,
            "file" => {
                fs::write(&pending, b"pending").unwrap();
                Storage::Unavailable { kind: "Corrupt" }
            }
            _ => Storage::Unavailable { kind },
        };
        let mut d = CoreDispatcher::new(&paths, storage);
        for input in [
            json!({"backupId":summary["backupId"],"dryRun":true}),
            restore_input(&d, &summary),
        ] {
            let error = d.backups(RESTORE, &input, false).unwrap_err();
            if matches!(kind, "InUse" | "NewerDatabase") {
                assert_eq!(error.code, "STORAGE_UNAVAILABLE");
                assert_eq!(error.values.unwrap()["kind"], kind);
            } else {
                assert_eq!(error.code, "CONFLICT");
            }
            assert!(!paths.bundle_replacement().exists());
            assert_eq!(fs::read(&paths.database).unwrap(), original);
        }
    }
    assert_eq!(fs::read(pending).unwrap(), b"pending");
}

fn interrupt_background_import(d: &CoreDispatcher<'_>, id: &str) {
    d.create_persona(&json!({"personaId":id,"dryRun":false,
        "seedJson":json!({"name":id,"profile":"Profile","beliefs":[]}).to_string(),
        "backgroundsJson":json!([{"text":"Orion star atlas"}]).to_string()}))
        .unwrap();
    let path = d
        .paths
        .root
        .join("personas")
        .join(id)
        .join("creation.v1.json");
    let mut receipt = read(&path);
    receipt["complete"] = json!(false);
    write_json(&path, &receipt).unwrap();
}

#[test]
fn v1_discard_preserves_the_pause_and_removes_incomplete_persona_bindings() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    interrupt_background_import(&d, "partial");
    assert_eq!(d.current_scopes().unwrap().len(), 1);
    let backup = d
        .backups(CREATE, &json!({"kind":"manual","format":"database"}), false)
        .unwrap();
    let input = discard_input(&mut d, &backup["backupId"]);
    let result = d.discard_and_restore(&input).unwrap();
    assert_eq!(result["status"], "restored");
    assert!(d.jobs.cancel_token().is_some());
    assert!(d.current_scopes().unwrap().is_empty());
    assert_eq!(create(&mut d).0["personaCount"], 0);
}

#[test]
fn discard_archives_invalid_layouts_and_keeps_readable_persona_bindings() {
    for damage in [
        "invalid_name",
        "database_directory",
        #[cfg(unix)]
        "linked_persona",
        #[cfg(unix)]
        "linked_database",
    ] {
        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let database = json!({"kind":"manual","format":"database"});
        let backup = d.backups(CREATE, &database, false).unwrap();
        create_persona(&d, "mira");
        let readable = d.initialize_persona("mira").unwrap();
        let personas = paths.root.join("personas");
        let bad = personas.join("broken");
        let db = bad.join("persona.db");
        let marker = match damage {
            "invalid_name" => {
                let dir = personas.join("mira copy");
                platform::ensure_private_directory(&dir).unwrap();
                fs::write(dir.join("persona.db"), b"broken").unwrap();
                dir.join("persona.db")
            }
            "database_directory" => {
                platform::ensure_private_directory(&bad).unwrap();
                fs::create_dir(&db).unwrap();
                db
            }
            #[cfg(unix)]
            "linked_persona" => {
                std::os::unix::fs::symlink("missing", &bad).unwrap();
                bad
            }
            #[cfg(unix)]
            "linked_database" => {
                platform::ensure_private_directory(&bad).unwrap();
                std::os::unix::fs::symlink("missing", &db).unwrap();
                db
            }
            _ => unreachable!(),
        };
        assert!(d.backups(CREATE, &database, false).is_err(), "{damage}");
        let input = discard_input(&mut d, &backup["backupId"]);
        let result = d.discard_and_restore(&input).unwrap();
        assert_eq!(result["status"], "restored", "{damage}");
        let archive = Path::new(result["archivePath"].as_str().unwrap());
        let archived = archive.join(marker.strip_prefix(&paths.root).unwrap());
        match damage {
            "invalid_name" => assert_eq!(fs::read(archived).unwrap(), b"broken"),
            "database_directory" => assert!(archived.is_dir()),
            _ => assert_eq!(fs::read_link(archived).unwrap(), Path::new("missing")),
        }
        let previous = paths
            .root
            .join("backups")
            .join(result["preRestoreBackupId"].as_str().unwrap());
        assert_eq!(
            read(&previous.join(INVENTORY))["personaScopes"],
            json!([readable])
        );
        let logs = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap();
        assert!(logs.contains("PERSONA_BINDINGS_UNAVAILABLE"), "{damage}");
    }
}

#[test]
fn v1_backup_refuses_unreadable_inventory_and_bindings() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "mira");
    damage_persona(&paths, "corrupt");
    let request = json!({"kind":"manual","format":"database"});
    assert!(d.backups(CREATE, &request, false).is_err());
    fs::rename(
        paths.root.join("personas/mira"),
        paths.root.join("personas/invalid id"),
    )
    .unwrap();
    assert!(d.backups(CREATE, &request, false).is_err());
    assert!(!paths.root.join("backups").exists());
}

fn discard_incomplete(plan: &Value) -> Value {
    json!({"dryRun":false,"discardIncompletePersonas":true,
        "expectedIncompletePersonasDigest":plan["incompletePersonasDigest"]})
}

#[test]
fn incomplete_persona_recovery_unblocks_bundles_and_preserves_complete_personas() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "live");
    d.initialize_persona("live").unwrap();
    let before = d.core().unwrap().list_scopes(&d.cancel).unwrap();
    for id in ["empty", "partial"] {
        if id == "empty" {
            platform::ensure_private_directory(&paths.root.join("personas/empty")).unwrap();
        } else {
            interrupt_background_import(&d, id);
            assert_eq!(
                d.core().unwrap().list_scopes(&d.cancel).unwrap().len(),
                before.len() + 1
            );
        }
        let error = d.backups(CREATE, &request(), false).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGUMENT");
        assert!(
            error.message.contains(id)
                && error
                    .message
                    .contains("memnive persona recover --discard-incomplete"),
            "{error:?}"
        );
        let plan = d.persona_recover(&json!({"dryRun":true})).unwrap();
        assert_eq!(plan["incompletePersonas"], json!([{"personaId":id}]));
        assert!(plan["incompletePersonasDigest"].is_string());
        let result = d.persona_recover(&discard_incomplete(&plan)).unwrap();
        let archive = Path::new(result["archivePath"].as_str().unwrap());
        assert_eq!(
            archive.parent().unwrap(),
            paths.root.join("discarded-personas").join("incomplete")
        );
        Uuid::parse_str(archive.file_name().unwrap().to_str().unwrap()).unwrap();
        assert!(archive.join("personas").join(id).is_dir());
        assert!(!paths.root.join("personas").join(id).exists());
        let after = d.core().unwrap().list_scopes(&d.cancel).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after[0].id, before[0].id);
        assert_eq!(create(&mut d).0["personaCount"], 1);
    }
}

#[test]
fn incomplete_persona_recovery_rejects_stale_receipts_damaged_directories_and_shared_scopes() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    interrupt_background_import(&d, "partial");
    let dir = paths.root.join("personas/partial");
    let receipt = dir.join("creation.v1.json");
    let preview = json!({"dryRun":true});
    let first = d.persona_recover(&preview).unwrap();
    let mut changed = read(&receipt);
    changed["inputHash"] = json!("f".repeat(64));
    write_json(&receipt, &changed).unwrap();
    let stale = d.persona_recover(&discard_incomplete(&first)).unwrap_err();
    assert_eq!(stale.reason, Some("CONFIRMATION_REQUIRED"));
    let second = d.persona_recover(&preview).unwrap();
    config::select_persona(&paths, None);
    let stale = d.persona_recover(&discard_incomplete(&second)).unwrap_err();
    assert_eq!(stale.reason, Some("CONFIRMATION_REQUIRED"));

    create_persona(&d, "live");
    let live = paths.root.join("personas/live/persona.db");
    fs::copy(dir.join("persona.db"), &live).unwrap();
    let plan = d.persona_recover(&preview).unwrap();
    let discard = discard_incomplete(&plan);
    assert_eq!(d.persona_recover(&discard).unwrap_err().code, "CONFLICT");
    assert_eq!(d.core().unwrap().list_scopes(&d.cancel).unwrap().len(), 1);
    assert!(!paths.incomplete_journal().exists());
    fs::remove_file(&receipt).unwrap();
    for invalid in [None, Some(b"broken".as_slice())] {
        if let Some(bytes) = invalid {
            config::write_secure(&receipt, bytes).unwrap();
        }
        let plan = d.persona_recover(&preview).unwrap();
        assert_eq!(plan["incompletePersonas"], json!([]));
        assert!(plan["incompletePersonasDigest"].is_null());
        assert!(d.persona_recover(&discard).is_err());
        assert!(dir.join("persona.db").exists());
        assert!(d.backups(CREATE, &request(), false).is_err());
    }
    write_json(&receipt, &changed).unwrap();
    fs::write(dir.join(".DS_Store"), b"private contents").unwrap();
    let result = d.persona_recover(&preview).unwrap();
    assert!(memnive_protocol::contract::operation_output(
        "admin.persona.recover",
        &result
    ));
    let damage = &result["damagedPersonas"][0];
    assert_eq!(damage["personaId"], "partial");
    assert!(damage["reason"].as_str().unwrap().contains(".DS_Store"));
    assert!(!damage.to_string().contains("private contents"));
    let error = d.backups(CREATE, &request(), false).unwrap_err();
    assert_eq!(error.values.unwrap()["entry"], ".DS_Store");
    assert_eq!(
        d.persona_recover(&preview).unwrap()["incompletePersonas"],
        json!([])
    );
    assert!(d.persona_recover(&discard).is_err());
}

#[test]
fn incomplete_persona_recovery_skips_uninitialized_databases_only_during_preview() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    interrupt_background_import(&d, "broken");
    let path = paths.root.join("personas/broken/persona.db");
    Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 0)
        .unwrap();
    platform::ensure_private_directory(&paths.root.join("personas/empty")).unwrap();
    let plan = d.persona_recover(&json!({"dryRun":true})).unwrap();
    assert_eq!(plan["incompletePersonas"], json!([{"personaId":"empty"}]));
    assert_eq!(plan["remoteSavePending"]["present"], false);
    assert_eq!(plan["totalUndeliverableTurns"], 0);
    assert_eq!(
        d.persona_recover(&discard_incomplete(&plan))
            .unwrap_err()
            .code,
        "CONFLICT"
    );
    assert!(!paths.incomplete_journal().exists());
}

#[test]
fn incomplete_persona_recovery_preserves_unbound_empty_private_scopes() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    interrupt_background_import(&d, "partial");
    let unbound = d
        .core()
        .unwrap()
        .create_scope(
            &format!("psynive-{}", Uuid::new_v4().simple()),
            &[],
            &[],
            &d.cancel,
        )
        .unwrap();
    let plan = d.persona_recover(&json!({"dryRun":true})).unwrap();
    d.persona_recover(&discard_incomplete(&plan)).unwrap();
    let scopes = d.core().unwrap().list_scopes(&d.cancel).unwrap();
    assert_eq!(scopes.len(), 1);
    assert_eq!(scopes[0].id, unbound);
    let err = d.backups(CREATE, &request(), false).unwrap_err();
    assert!(err.message.contains("Unbound persona Scope"));
}

#[test]
fn incomplete_persona_recovery_rejects_changed_bindings_work_scopes_and_unknown_schema() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    interrupt_background_import(&d, "partial");
    let preview = json!({"dryRun":true});
    let first = d.persona_recover(&preview).unwrap();
    let work = d
        .core()
        .unwrap()
        .create_scope("work", &[], &[], &d.cancel)
        .unwrap();
    let path = paths.root.join("personas/partial/persona.db");
    let db = Connection::open(&path).unwrap();
    db.execute("UPDATE shared_material SET scope_id = ?1", [work])
        .unwrap();
    let changed = d.persona_recover(&preview).unwrap();
    assert_ne!(
        first["incompletePersonasDigest"],
        changed["incompletePersonasDigest"]
    );
    assert_eq!(
        d.persona_recover(&discard_incomplete(&first))
            .unwrap_err()
            .reason,
        Some("CONFIRMATION_REQUIRED")
    );
    assert_eq!(
        d.persona_recover(&discard_incomplete(&changed))
            .unwrap_err()
            .code,
        "CONFLICT"
    );
    db.pragma_update(None, "user_version", 123).unwrap();
    assert!(d.persona_recover(&discard_incomplete(&changed)).is_err());
    assert_eq!(d.core().unwrap().list_scopes(&d.cancel).unwrap().len(), 2);
    assert!(!paths.incomplete_journal().exists());
    assert!(path.is_file());
}

#[cfg(unix)]
#[test]
fn incomplete_persona_recovery_never_follows_a_linked_directory() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    create_persona(&d, "live");
    let dir = paths.root.join("personas/empty");
    platform::ensure_private_directory(&dir).unwrap();
    let plan = d.persona_recover(&json!({"dryRun":true})).unwrap();
    let target = paths.root.join("elsewhere");
    fs::rename(&dir, &target).unwrap();
    std::os::unix::fs::symlink(&target, &dir).unwrap();
    assert!(d.persona_recover(&discard_incomplete(&plan)).is_err());
    assert!(dir.is_symlink());
    assert!(target.is_dir());
    assert!(!paths.incomplete_journal().exists());
}

#[test]
fn incomplete_persona_recovery_archives_empty_database_and_cleans_only_receipt_temps() {
    let (_home, paths) = home();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let root = paths.root.join("personas");
    platform::ensure_private_directory(&root).unwrap();
    let dir = root.join("partial");
    platform::ensure_private_directory(&dir).unwrap();
    platform::ensure_private_directory(&root.join("other")).unwrap();
    write_json(
        &dir.join("creation.v1.json"),
        &json!({"inputHash":"a".repeat(64),"backgroundCount":0,"complete":false}),
    )
    .unwrap();
    platform::open_private_file(&dir.join("persona.db"), true).unwrap();
    let tmp = dir.join(".creation.v1.json.123.0123456789abcdef.tmp");
    fs::write(&tmp, b"partial").unwrap();
    let unknown = dir.join(".creation.v1.json.123.bad.tmp");
    fs::write(&unknown, b"").unwrap();
    let preview = json!({"dryRun":true});
    assert_eq!(
        d.persona_recover(&preview).unwrap()["damagedPersonas"][0]["personaId"],
        "partial"
    );
    assert!(!tmp.exists());
    fs::remove_file(unknown).unwrap();
    let plan = d.persona_recover(&preview).unwrap();
    assert_eq!(
        plan["incompletePersonas"],
        json!([{"personaId":"other"},{"personaId":"partial"}])
    );
    let result = d.persona_recover(&discard_incomplete(&plan)).unwrap();
    let archive = Path::new(result["archivePath"].as_str().unwrap());
    assert!(archive.join("personas/partial/persona.db").is_file());
    assert!(archive.join("personas/other").is_dir());
}
