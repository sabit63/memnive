use crate::cli_invoke::invoke;
use memnive::platform::PlatformPaths;
use memnive_core::{Cancel, Core};
use psynive_core::{ContextDelivery, SharedPersona, TurnMessage};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc};

async fn run(home: &Path, args: &[&str], ok: bool) -> Value {
    let output = invoke(home, &[&["persona"], args, &["--json"]].concat(), None).await;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.success(), ok, "{args:?} {stdout} {stderr}");
    for secret in ["private", "灯台", "templateJson"] {
        assert!(
            !stdout.contains(secret) && !stderr.contains(secret),
            "{args:?}"
        );
    }
    serde_json::from_str(&stdout).unwrap()
}

#[tokio::test]
async fn persona_icons_create_set_clear_and_copy_use_the_reviewed_files() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::write(
        home.join("seed"),
        r#"{"name":"Mira","profile":"test","beliefs":[]}"#,
    )
    .unwrap();
    let image = home.join("image.bin");
    image::RgbImage::new(4, 5)
        .save_with_format(&image, image::ImageFormat::WebP)
        .unwrap();
    let create = ["create", "source", "--seed", "seed", "--icon", "image.bin"];
    let preview = run(home, &[&create[..], &["--dry-run"]].concat(), true).await;
    let info = &preview["data"]["icon"];
    assert_eq!(info["sourceFormat"], "webp");
    assert_eq!(info["sourceBytes"], fs::metadata(&image).unwrap().len());
    assert!(info["storedBytes"].as_u64().unwrap() <= 96 * 1024);
    assert_eq!(info["sourceSha256"].as_str().unwrap().len(), 64);
    run(home, &[&create[..], &["--yes"]].concat(), true).await;
    let plain = run(home, &["create", "plain", "--seed", "seed", "--yes"], true).await;
    assert!(plain["data"].get("icon").is_none());
    let receipt: Value = serde_json::from_slice(
        &fs::read(home.join(".memnive/personas/plain/creation.v1.json")).unwrap(),
    )
    .unwrap();
    // SHA-256 of the original two-element [normalized seed, null] input.
    assert_eq!(
        receipt["inputHash"],
        "e96c857360536dfdeabbfc6626f4631cd581f3adfcd08e7e613c314f128653a7"
    );
    let inventory = async || run(home, &["list"], true).await["data"]["personas"].clone();
    let entries = inventory().await;
    assert_eq!(entries[0]["hasIcon"], false);
    assert_eq!(entries[1]["hasIcon"], true);
    assert!(
        entries
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("icon").is_none())
    );
    let stored =
        |id: &str| SharedPersona::inspect_icon(&home.join(".memnive/personas").join(id)).unwrap();
    let original = stored("source").unwrap();
    run(
        home,
        &["create", "source", "--seed", "seed", "--yes"],
        false,
    )
    .await;
    image::RgbImage::from_pixel(2, 2, image::Rgb([255, 0, 0]))
        .save_with_format(&image, image::ImageFormat::Png)
        .unwrap();
    run(home, &[&create[..], &["--yes"]].concat(), false).await;
    let set = ["icon", "set", "source", "image.bin"];
    let next = run(home, &[&set[..], &["--dry-run"]].concat(), true).await;
    assert_eq!(next["data"]["outcome"], "planned");
    assert_eq!(next["data"]["hasIcon"], true);
    assert!(next["data"].get("icon").is_none());
    assert_eq!(stored("source").unwrap(), original);
    let saved = run(home, &[&set[..], &["--yes"]].concat(), true).await;
    assert_eq!(saved["data"]["hasIcon"], true);
    assert!(saved["data"].get("icon").is_none());
    let replacement = stored("source").unwrap();
    assert_ne!(replacement, original);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(256, 256))
        .unwrap();
    jpeg.truncate(jpeg.len() / 2);
    jpeg.extend([0xff, 0xd9]);
    fs::write(&image, jpeg).unwrap();
    let error = run(home, &[&set[..], &["--yes"]].concat(), false).await;
    assert!(
        error
            .to_string()
            .contains("Use a still PNG, JPEG or WebP up to 3 MiB and 4096 pixels per side.")
    );
    assert_eq!(stored("source").unwrap(), replacement);
    let fork = invoke(
        home,
        &[
            "persona",
            "fork",
            "source",
            "copy",
            "--seed",
            "seed",
            "--copy-icon",
            "--yes",
            "--json",
        ],
        None,
    )
    .await;
    assert!(fork.status.success(), "{fork:?}");
    let preview = run(home, &["icon", "clear", "source", "--dry-run"], true).await;
    assert_eq!(preview["data"]["hasIcon"], false);
    assert!(preview["data"].get("icon").is_none());
    assert_eq!(stored("source").unwrap(), replacement);
    let cleared = run(home, &["icon", "clear", "source", "--yes"], true).await;
    assert_eq!(cleared["data"]["hasIcon"], false);
    assert!(cleared["data"].get("icon").is_none());
    let entries = inventory().await;
    assert_eq!(entries[0]["hasIcon"], true);
    assert_eq!(entries[2]["hasIcon"], false);
    assert_eq!(stored("copy").unwrap(), replacement);
    assert!(stored("source").is_none());
    fs::write(&image, b"<svg/>").unwrap();
    let error = run(home, &[&set[..], &["--yes"]].concat(), false).await;
    assert!(error.to_string().contains("PNG"), "{error}");
}

fn add_experience(home: &Path, id: &str) {
    let paths = PlatformPaths::for_home(home).unwrap();
    let dir = paths.root.join("personas").join(id);
    let core = Arc::new(Core::open(&paths.database).unwrap());
    let persona = SharedPersona::open(&dir, core).unwrap();
    let cancel = Cancel::new();
    let message = |key| TurnMessage {
        text: "private conversation",
        occurred_at: 123,
        dedupe_key: Some(key),
    };
    persona
        .commit_turn(
            "memnive-user",
            "session",
            message("question"),
            message("answer"),
            ContextDelivery::Supplied,
            &cancel,
        )
        .unwrap();
    persona
        .record_note("memnive-user", "private note", 123, &cancel)
        .unwrap();
    drop(persona);
    // Model a learned belief supported by a real turn without a model call.
    rusqlite::Connection::open(dir.join("persona.db"))
        .unwrap()
        .execute_batch(
            "
        INSERT INTO belief(statement,is_seed) VALUES ('private belief',0);
        INSERT INTO belief_trace(belief_id,trace_id,origin,stance)
        SELECT last_insert_rowid(),trace_id,1,'support' FROM experience_trace;
    ",
        )
        .unwrap();
}

fn learned(home: &Path, id: &str) -> i64 {
    rusqlite::Connection::open(home.join(".memnive/personas").join(id).join("persona.db"))
        .unwrap()
        .query_row(
            "SELECT count(*) FROM belief WHERE is_seed=0 AND statement='private belief'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn persona_export_round_trips_only_seed_and_shared_backgrounds() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let (home, other) = (source.path(), target.path());
    let seed = json!({"name":"Mira","profile":"灯台守","beliefs":["fixed"],"revisable_beliefs":["initial"],"voice":{"style":"quiet"}});
    let docs = json!([
        {"text":"灯台"},
        {"text":"private background","partner_id":"memnive-user"},
        {"text":"epoch","occurred_at":"1970-01-01T00:00:00Z"},
        {"text":"later","occurred_at":"2025-01-01T09:00:00.123+09:00"}
    ]);
    fs::write(home.join("seed"), seed.to_string()).unwrap();
    fs::write(home.join("docs"), docs.to_string()).unwrap();
    run(
        home,
        &[
            "create",
            "original",
            "--seed",
            "seed",
            "--backgrounds",
            "docs",
            "--yes",
        ],
        true,
    )
    .await;
    add_experience(home, "original");
    assert_eq!(learned(home, "original"), 1);

    let file = home.join("backup.json");
    let export = |flag| ["export", "original", "--output", "backup.json", flag];
    let plan = run(home, &export("--dry-run"), true).await;
    assert!(!file.exists());
    let saved = run(home, &export("--yes"), true).await;
    let bytes = fs::read(&file).unwrap();
    assert_eq!(plan["data"], saved["data"]);
    assert_eq!(
        saved["data"],
        json!({"output":"backup.json","backgroundCount":3,"totalBytes":bytes.len()})
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let seed: psynive_core::Seed = serde_json::from_value(seed).unwrap();
    let template: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        template,
        json!({"formatVersion":1,"kind":"seed","seed":seed,"backgrounds":[
            {"text":"epoch","occurred_at":"1970-01-01T00:00:00.000Z"},
            {"text":"later","occurred_at":"2025-01-01T00:00:00.123Z"},
            {"text":"灯台"}
        ]})
    );
    run(home, &export("--yes"), false).await;
    assert_eq!(fs::read(&file).unwrap(), bytes);
    #[cfg(unix)]
    {
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("missing", &file).unwrap();
        run(home, &export("--yes"), false).await;
        assert!(file.is_symlink());
        assert!(!home.join("missing").exists());
    }

    fs::write(other.join("copy.json"), bytes).unwrap();
    let create = |flag| ["create", "copy", "--from-template", "copy.json", flag];
    for flag in ["--dry-run", "--yes"] {
        let result = run(other, &create(flag), true).await;
        assert_eq!(result["data"]["creationState"], "new");
        assert_eq!(result["data"]["backgroundCount"], 3);
    }
    assert_eq!(learned(other, "copy"), 0);
    run(
        other,
        &["export", "copy", "--output", "again", "--yes"],
        true,
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(other.join("again")).unwrap()).unwrap(),
        template
    );
    add_experience(other, "copy");
    let preview = create("--dry-run");
    for args in [&preview[..], &preview[..4], &create("--yes")[..]] {
        let result = run(other, args, true).await;
        assert_eq!(result["data"]["creationState"], "alreadyComplete");
        assert_eq!(result["data"]["outcome"], "unchanged");
    }
    assert_eq!(learned(other, "copy"), 1);
}

#[tokio::test]
async fn persona_export_round_trips_seed_without_voice() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let seed = json!({"name":"Mira","profile":"灯台守","beliefs":[]});
    fs::write(home.join("seed"), seed.to_string()).unwrap();
    run(
        home,
        &["create", "original", "--seed", "seed", "--yes"],
        true,
    )
    .await;
    run(
        home,
        &["export", "original", "--output", "template", "--yes"],
        true,
    )
    .await;
    let read =
        |name: &str| serde_json::from_slice::<Value>(&fs::read(home.join(name)).unwrap()).unwrap();
    let template = read("template");
    assert_eq!(template["seed"].get("voice"), Some(&Value::Null));
    run(
        home,
        &["create", "copy", "--from-template", "template", "--yes"],
        true,
    )
    .await;
    run(
        home,
        &["export", "copy", "--output", "again", "--yes"],
        true,
    )
    .await;
    assert_eq!(read("again"), template);
}

#[tokio::test]
async fn persona_export_checks_output_directory_before_worker_start() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    for flag in ["--dry-run", "--yes"] {
        let result = run(
            home,
            &["export", "original", "--output", "missing/file", flag],
            false,
        )
        .await;
        assert!(
            result.to_string().contains("existing output directory"),
            "{result}"
        );
    }
    assert!(!home.join(".memnive").exists());
}

#[tokio::test]
async fn persona_template_rejects_invalid_or_ambiguous_material_before_bootstrap() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let file = home.join("template");
    let create = ["create", "copy", "--from-template", "template", "--yes"];
    let valid = r#"{"formatVersion":1,"kind":"seed","seed":{"name":"Mira","profile":"private","beliefs":[]},"backgrounds":[]}"#;
    for invalid in [
        valid.replace("Version\":1", "Version\":2"),
        valid.replace("\"kind\":\"seed\"", "\"kind\":\"other\""),
        valid.replace("\"kind\":", "\"kind\":\"seed\",\"kind\":"),
        valid.replace("\"name\":", "\"name\":\"other\",\"name\":"),
        valid.replace("\"name\":", "\"voice\":{\"a\":1,\"a\":2},\"name\":"),
        valid.replace("\"name\":", "\"extra\":1,\"name\":"),
        valid.replace(",\"backgrounds\":[]", ""),
        valid.replace("\"backgrounds\":[]", "\"extra\":1,\"backgrounds\":[]"),
        valid.replace("\"backgrounds\":[]", "\"backgrounds\":null"),
    ] {
        fs::write(&file, invalid).unwrap();
        run(home, &create, false).await;
    }
    for field in [
        r#""partner_id":"memnive-user""#,
        r#""partner_id":null"#,
        r#""text":"second""#,
        r#""occurred_at":null"#,
        r#""extra":1"#,
        r#""occurred_at":"2025-01-01T00:00:00.0001Z""#,
        r#""occurred_at":"9999-12-31T23:59:59-01:00""#,
        r#""occurred_at":"2016-12-31T23:59:60Z""#,
    ] {
        let invalid = valid.replace(
            r#""backgrounds":[]"#,
            &format!(r#""backgrounds":[{{"text":"private",{field}}}]"#),
        );
        fs::write(&file, invalid).unwrap();
        run(home, &create, false).await;
    }
    // The source fits on disk, but its escaped create envelope exceeds 8 MiB.
    let padding = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES - valid.len();
    fs::write(
        &file,
        valid.replace(r#""name""#, &format!(r#"{}"name""#, " ".repeat(padding))),
    )
    .unwrap();
    let rejected = run(home, &create, false).await;
    assert!(rejected.to_string().contains("8 MiB"));

    fs::write(&file, valid).unwrap();
    run(
        home,
        &["create", "copy", "--from-template", "template", "--dry-run"],
        true,
    )
    .await;
    for extra in ["--seed", "--backgrounds"] {
        assert!(
            !invoke(
                home,
                &[&["persona"], &create[..], &[extra, "template"]].concat(),
                None
            )
            .await
            .status
            .success()
        );
    }
    assert!(
        !invoke(home, &["persona", "create", "copy", "--yes"], None)
            .await
            .status
            .success()
    );
    assert!(!home.join(".memnive").exists());
}

#[tokio::test]
async fn persona_belief_list_and_delete_require_review_and_report_dependents() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::write(
        home.join("seed"),
        r#"{"name":"Mira","profile":"test","beliefs":["Fixed."]}"#,
    )
    .unwrap();
    run(home, &["create", "mira", "--seed", "seed", "--yes"], true).await;
    add_experience(home, "mira");
    rusqlite::Connection::open(home.join(".memnive/personas/mira/persona.db"))
        .unwrap()
        .execute_batch(
            "INSERT INTO belief(statement,is_seed) VALUES ('dependent belief',0);
            INSERT INTO belief_replacement(belief_id,replaces_id) VALUES (2,1);
            INSERT INTO belief_read(belief_id,read_id) VALUES (3,2);",
        )
        .unwrap();

    let list = ["persona", "belief", "list", "mira", "--json"];
    let output = invoke(home, &list, None).await;
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let beliefs = &listed["data"]["beliefs"];
    assert_eq!(beliefs[0]["seed"], true, "{listed}");
    assert_eq!(beliefs[1]["beliefId"], 2);
    assert_eq!(beliefs[1]["statement"], "private belief");
    assert_eq!(beliefs[2]["statement"], "dependent belief");
    assert!(listed["data"].get("values").is_none());
    let seed = run(home, &["belief", "delete", "mira", "1", "--dry-run"], false).await;
    assert_eq!(seed["issues"][0]["code"], "INVALID_ARGUMENT");
    assert!(
        seed["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Seed")
    );
    let delete = ["persona", "belief", "delete", "mira", "2"];
    let call =
        async |flags: &[&str]| invoke(home, &[delete.as_slice(), flags].concat(), None).await;
    let human = call(&["--dry-run"]).await;
    assert!(human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    for field in [
        "private belief",
        "dependent belief",
        "Belief Id: 2",
        "Belief Id: 3",
        "Links: 1",
        "Exceptions: 0",
        "Replacements: 1",
        "previously replaced beliefs take effect again",
    ] {
        assert!(text.contains(field), "{text}");
    }
    let planned = call(&["--dry-run", "--json"]).await;
    let planned: Value = serde_json::from_slice(&planned.stdout).unwrap();
    assert_eq!(planned["data"]["outcome"], "planned");
    assert_eq!(
        planned["data"]["deletedBeliefs"][1]["statement"],
        "dependent belief"
    );
    for flags in [&[][..], &["--json"][..]] {
        let refused = call(flags).await;
        assert_eq!(refused.status.code(), Some(64));
        assert!(
            String::from_utf8_lossy(&[refused.stdout, refused.stderr].concat()).contains("--yes")
        );
    }
    assert_eq!(learned(home, "mira"), 1);
    let applied = call(&["--json", "--yes"]).await;
    let applied: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied["data"]["outcome"], "applied", "{applied}");
    assert_eq!(
        applied["data"]["deletedBeliefs"],
        planned["data"]["deletedBeliefs"]
    );
    assert_eq!(learned(home, "mira"), 0);
    let after = run(home, &["belief", "list", "mira"], true).await;
    assert_eq!(after["data"]["beliefs"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn persona_fork_previews_private_material_and_applies_only_the_reviewed_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::write(
        home.join("seed"),
        r#"{"name":"Mira","profile":"first","beliefs":[]}"#,
    )
    .unwrap();
    run(home, &["create", "source", "--seed", "seed", "--yes"], true).await;
    add_experience(home, "source");
    let page = invoke(
        home,
        &["persona", "fork-source", "source", "notes", "--json"],
        None,
    )
    .await;
    let result: Value = serde_json::from_slice(&page.stdout).unwrap();
    let item = &result["data"]["items"][0];
    assert_eq!(item["text"], "private note", "{result}");
    fs::write(
        home.join("seed"),
        r#"{"name":"New","profile":"edited","beliefs":[]}"#,
    )
    .unwrap();
    fs::write(home.join("notes"), r#"["private addition"]"#).unwrap();
    fs::write(
        home.join("docs"),
        r#"[{"text":"private summary"},{"text":"Shared","partner_id":null}]"#,
    )
    .unwrap();
    async fn fork(home: &Path, args: &[&str], ok: bool) -> Value {
        let output = invoke(home, &[&["persona"], args, &["--json"]].concat(), None).await;
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.success(), ok, "{args:?} {stdout}");
        for secret in [
            "private note",
            "private addition",
            "private summary",
            "private belief",
            "private conversation",
        ] {
            assert!(!stdout.contains(secret));
        }
        serde_json::from_str(&stdout).unwrap()
    }
    let args = [
        "fork",
        "source",
        "copy",
        "--seed",
        "seed",
        "--notes",
        item["inputId"].as_str().unwrap(),
        "--additional-notes",
        "notes",
        "--additional-backgrounds",
        "docs",
        "--work-boundary",
        "--allow-global-additional-backgrounds",
    ];
    let human = invoke(
        home,
        &[&["persona"][..], &args, &["--dry-run"]].concat(),
        None,
    )
    .await;
    let text = String::from_utf8(human.stdout).unwrap();
    for label in [
        "Source Persona Id",
        "Direction Policy",
        "Notes Included",
        "Values reset",
        "Forgetting is independent",
        "including private memnive-user backgrounds, to the configured embedding provider",
        "Global Background Count",
        "Private Background Count",
        "Target Work Boundary",
    ] {
        assert!(text.contains(label), "{text}");
    }
    let plan = fork(home, &[args.as_slice(), &["--dry-run"]].concat(), true).await;
    assert_eq!(plan["data"]["noteCount"], 2);
    assert_eq!(plan["data"]["targetWorkBoundary"], true);
    fork(home, &args, false).await;
    let refused = fork(home, &[args.as_slice(), &["--yes"]].concat(), false).await;
    assert!(
        refused.to_string().contains("--expected-source-generation"),
        "{refused}"
    );
    assert!(refused.to_string().contains("--expected-snapshot-digest"));
    assert!(!home.join(".memnive/personas/copy").exists());
    let pinned = [
        args.as_slice(),
        &[
            "--yes",
            "--expected-source-generation",
            plan["data"]["expectedSourceGeneration"].as_str().unwrap(),
            "--expected-snapshot-digest",
            plan["data"]["expectedSnapshotDigest"].as_str().unwrap(),
        ],
    ]
    .concat();
    fs::write(home.join("notes"), r#"["changed"]"#).unwrap();
    assert_eq!(
        fork(home, &pinned, false).await["issues"][0]["category"],
        "CONFLICT"
    );
    fs::write(home.join("notes"), r#"["private addition"]"#).unwrap();
    assert_eq!(
        fork(home, &pinned, true).await["data"]["outcome"],
        "applied"
    );
    assert_eq!(learned(home, "copy"), 0);
    let template = home.join("export");
    fork(
        home,
        &["export", "copy", "--output", "export", "--yes"],
        true,
    )
    .await;
    let exported: Value = serde_json::from_slice(&fs::read(template).unwrap()).unwrap();
    assert_eq!(exported["seed"]["profile"], "edited");
    assert_eq!(exported["backgrounds"], json!([{"text":"Shared"}]));
    fork(
        home,
        &["fork", "copy", "another", "--seed", "seed", "--yes"],
        true,
    )
    .await;
    fork(home, &["delete", "source", "--yes"], true).await;
    assert_eq!(
        fork(home, &pinned, true).await["data"]["creationState"],
        "alreadyComplete"
    );
}
