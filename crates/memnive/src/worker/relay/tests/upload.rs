use super::*;
use crate::upload::{Report, Upload};
use crate::{transfer_ledger::TransferLedger, worker::storage::Storage};
use memnive_core::{Cancel, ConversationId, EnvironmentId, SaveInput, ScopeId};

fn populate(
    paths: &PlatformPaths,
    env: EnvironmentId,
    conversation: ConversationId,
    count: usize,
) -> ScopeId {
    let Storage::Available { core, .. } = Storage::open(paths) else {
        panic!("storage")
    };
    let cancel = Cancel::new();
    core.register_environment(env, &LocalEnvironment::detect(paths).unwrap().info, &cancel)
        .unwrap();
    let scope = core.create_scope("work", &[], &[], &cancel).unwrap();
    let inputs = (0..count)
        .map(|i| SaveInput {
            scope_id: scope,
            environment_id: env,
            time_zone: Some("Asia/Tokyo".into()),
            body: format!("message {i} sk-12345678901234567890"),
            speaker: Some("user".into()),
            source_tag: Some("sk-12345678901234567890".into()),
            occurred_at: Some(123_456_789),
            conversation_id: (i == 0).then_some(conversation),
            dedupe_key: None,
        })
        .collect::<Vec<_>>();
    for batch in inputs.chunks(100) {
        let results = core.save_many(batch, &cancel).unwrap();
        assert!(
            results
                .iter()
                .all(|o| matches!(o, memnive_core::SaveManyOutcome::Saved(_))),
            "{results:?}"
        );
    }
    scope
}

#[tokio::test]
async fn upload_checks_reviewed_permissions_on_each_batch_and_keeps_rejected_rows_local() {
    let (_a, a) = home();
    let (_b, b) = home();
    let conversation = ConversationId::from_bytes(*Uuid::new_v4().as_bytes());
    let target = populate(&a, EnvironmentId::from_bytes([8; 16]), conversation, 0);
    let env = EnvironmentId::from_bytes([7; 16]);
    let source = populate(&b, env, conversation, 129);
    // Legacy records must be rejected locally, before sending a batch.
    let core = memnive_core::Core::open(&b.database).unwrap();
    for (speaker, occurred_at) in [
        ("sk-aaaaaaaaaaaaa", None),
        ("user", Some(253_402_300_800_000)),
    ] {
        core.save(
            &SaveInput {
                scope_id: source,
                environment_id: env,
                time_zone: None,
                body: "legacy".into(),
                speaker: Some(speaker.into()),
                source_tag: None,
                occurred_at,
                conversation_id: None,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
    }
    drop(core);
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    capture::register(&b, &registry);
    let settings = Settings::read(&b).unwrap().unwrap().offline();
    Settings::replace(&b, Some(&settings)).unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let mut client = Client::new(
        settings,
        Environment::from(&LocalEnvironment::detect(&b).unwrap()),
        b.home.clone(),
    );
    client.transport = Some((server.client.clone(), registry));
    let mut upload = Upload::start(&lease, Arc::new(client), None).await.unwrap();
    let local = upload.local(None).unwrap();
    let remote = upload.upstream().await.unwrap();
    let id = remote[0].scope_id;
    let confirmed =
        crate::upload::Destinations::from([(local[0].scope_id, remote[0].destination(id))]);
    let mut ledger = TransferLedger::open(&b, upload.database()).unwrap();
    ledger.map_scope(local[0].scope_id, id).unwrap();
    let mut admin = open(&server, "global-admin").await;
    let (socket, mut proxy) = tokio::io::duplex(65536);
    let mut upstream = std::mem::replace(&mut upload.stream, Box::new(socket));
    let intercept = async {
        for batch in 0..3 {
            let frame: Value = read(&mut proxy, frame::MAX_JSON_PAYLOAD_BYTES)
                .await
                .unwrap();
            assert!(!frame.to_string().contains("sk-aaaaaaaaaaaaa"));
            if batch != 0 {
                assert_eq!(
                    frame["action"]["destination"],
                    json!({"scopeId":id,"allowGeneration":false,"allowEmbedding":false})
                );
            }
            if batch == 2 {
                call(
                    &mut admin,
                    "admin.scope.update",
                    json!({"scopeId":id,"allowEmbedding":true}),
                )
                .await;
            }
            send(&mut upstream, &frame).await.unwrap();
            let reply: Reply = read(&mut upstream, 65536).await.unwrap();
            if batch == 2 {
                let Reply::Response { value, .. } = &reply else {
                    panic!("expected conflict")
                };
                assert_eq!(value["error"]["data"]["values"]["confirmedSaved"], 128);
            }
            send(&mut proxy, &reply).await.unwrap();
        }
    };
    let mut report = Report::default();
    let (result, ()) = tokio::join!(
        upload.send(&mut ledger, &local, &confirmed, &mut report),
        intercept
    );
    let error = result.unwrap_err();
    assert!(error.to_string().contains("CONFLICT"), "{error}");
    assert_eq!((report.saved, report.rejected), (128, 2));
    assert_eq!(upload.local(Some(&ledger)).unwrap()[0].pending, 3);
    drop(upload);
    server.shutdown().await.unwrap();
    let core = memnive_core::Core::open(&a.database).unwrap();
    assert_eq!(memories(&core, target).len(), 128);
}

#[tokio::test]
async fn upload_never_resends_forgotten_rows_after_a_lost_reply() {
    interrupted_upload(false).await;
}

#[tokio::test]
async fn upload_cancel_counts_rejections_and_resumes_without_duplicates() {
    interrupted_upload(true).await;
}

async fn interrupted_upload(cancel_after_batch: bool) {
    let (_a, a) = home();
    let (_b, b) = home();
    let conversation = ConversationId::from_bytes(*Uuid::new_v4().as_bytes());
    let env = EnvironmentId::from_bytes([7; 16]);
    let target = populate(&a, EnvironmentId::from_bytes([8; 16]), conversation, 1);
    let source = populate(&b, env, conversation, 257);
    let private = add_private_memory(&b);
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    capture::register(&b, &registry);
    let settings = Settings::read(&b).unwrap().unwrap().offline();
    Settings::replace(&b, Some(&settings)).unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let mut client = Client::new(
        settings,
        Environment::from(&LocalEnvironment::detect(&b).unwrap()),
        b.home.clone(),
    );
    client.transport = Some((server.client.clone(), registry.clone()));
    let client = Arc::new(client);
    let cancel = Cancel::new();
    let mut upload = Upload::start(
        &lease,
        client.clone(),
        cancel_after_batch.then(|| cancel.clone()),
    )
    .await
    .unwrap();
    assert_eq!(upload.database(), registry.database_id().unwrap());
    let stale = TransferLedger::open(&b, Uuid::new_v4()).unwrap();
    assert!(upload.local(Some(&stale)).is_err());
    drop(stale);
    let local = upload.local(None).unwrap();
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].pending, 257);
    let remote = upload.upstream().await.unwrap();
    let confirmed = crate::upload::Destinations::from([(
        local[0].scope_id,
        remote[0].destination(remote[0].scope_id),
    )]);
    let mut ledger = TransferLedger::open(&b, upload.database()).unwrap();
    ledger
        .map_scope(local[0].scope_id, remote[0].scope_id)
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    upload.set_progress(move |progress| {
        let crate::TransferProgress::Transferring { done, total } = progress else {
            panic!("unexpected stage")
        };
        tx.send((done, total)).unwrap();
        if cancel_after_batch && done == 128 {
            cancel.cancel();
        }
    });
    let mut report = Report::default();
    let result = if cancel_after_batch {
        upload
            .send(&mut ledger, &local, &confirmed, &mut report)
            .await
    } else {
        let (socket, mut proxy) = tokio::io::duplex(65536);
        let mut upstream = std::mem::replace(&mut upload.stream, Box::new(socket));
        let persisted = TransferLedger::open(&b, upload.database()).unwrap();
        let disconnect = async move {
            for kind in ["register", "import", "import"] {
                let frame: Value = read(&mut proxy, frame::MAX_JSON_PAYLOAD_BYTES)
                    .await
                    .unwrap();
                assert_eq!(frame["action"]["type"], kind);
                if kind == "import" {
                    // A process exit at this point cannot run error handling.
                    for row in frame["action"]["rows"].as_array().unwrap() {
                        let id = row["key"].as_str().unwrap().parse().unwrap();
                        assert!(persisted.contains(id).unwrap());
                    }
                }
                send(&mut upstream, &frame).await.unwrap();
                let reply: Reply = read(&mut upstream, 65536).await.unwrap();
                if kind == "import"
                    && frame["action"]["rows"][0]["body"]
                        .as_str()
                        .unwrap()
                        .starts_with("message 128 ")
                {
                    return;
                }
                send(&mut proxy, &reply).await.unwrap();
            }
            panic!("missing second batch");
        };
        let (result, ()) = tokio::join!(
            upload.send(&mut ledger, &local, &confirmed, &mut report),
            disconnect
        );
        result
    };
    assert!(result.is_err());
    assert!(report.may_have_sent);
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), [(0, 257), (128, 257)]);
    if cancel_after_batch {
        assert!(upload.local(Some(&ledger)).is_err());
    }
    assert_eq!((report.saved, report.rejected), (127, 1));
    assert!(report.reasons.keys().any(|s| s.contains("conversation_id")));
    drop(upload);
    drop(ledger);
    assert!(!Settings::read(&b).unwrap().unwrap().is_client());
    let (server, client) = if cancel_after_batch {
        (server, client)
    } else {
        server.shutdown().await.unwrap();
        let Storage::Available { core, .. } = Storage::open(&a) else {
            panic!("server storage")
        };
        let rows = memories(&core, target);
        let forgotten = rows
            .iter()
            .find(|r| r.body.starts_with("message 128 "))
            .unwrap();
        core.forget(target, &[forgotten.attributes.input_id], &Cancel::new())
            .unwrap();
        drop(core);
        let server = Worker::start_initialized(&a.home, None).await.unwrap();
        let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
        let mut client = Arc::try_unwrap(client).ok().unwrap();
        client.transport = Some((server.client.clone(), registry));
        (server, Arc::new(client))
    };
    let mut retry = Upload::start(&lease, client.clone(), None).await.unwrap();
    let mut ledger = TransferLedger::open(&b, retry.database()).unwrap();
    let mut local = retry.local(Some(&ledger)).unwrap();
    let mut stale: crate::upload::Scope = serde_json::from_value(
        json!({"scopeId":private,"name":"stale","allowGeneration":false,"allowEmbedding":false}),
    )
    .unwrap();
    stale.pending = 1;
    local.push(stale);
    let remaining = if cancel_after_batch { 130 } else { 2 };
    assert_eq!(local[0].pending, remaining);
    assert_eq!(local[0].mapped, Some(remote[0].scope_id));
    let mut report = Report::default();
    let (tx, rx) = std::sync::mpsc::channel();
    retry.set_progress(move |progress| {
        if let crate::TransferProgress::Transferring { done, total } = progress {
            tx.send((done, total)).unwrap();
        }
    });
    retry
        .send(&mut ledger, &local, &confirmed, &mut report)
        .await
        .unwrap();
    assert_eq!(
        (report.saved, report.duplicates, report.rejected),
        if cancel_after_batch {
            (129, 0, 1)
        } else {
            (1, 0, 1)
        }
    );
    assert_eq!(
        rx.try_iter().last(),
        Some((remaining as u64, remaining as u64))
    );
    assert_eq!(retry.local(Some(&ledger)).unwrap()[0].pending, 1);
    drop(retry);
    server.shutdown().await.unwrap();
    let Storage::Available { core, .. } = Storage::open(&a) else {
        panic!("server storage")
    };
    let page = memories(&core, target);
    let saved = if cancel_after_batch { 257 } else { 256 };
    assert_eq!(page.len(), saved);
    if !cancel_after_batch {
        assert!(!page.iter().any(|r| r.body.starts_with("message 128 ")));
    }
    let row = &page[1];
    assert_eq!(row.attributes.environment_id, env);
    assert_eq!(row.attributes.saved_time_zone, "Asia/Tokyo");
    assert_eq!(row.attributes.speaker.as_deref(), Some("user"));
    assert_eq!(row.attributes.occurred_at, Some(123_456_789));
    assert!(!row.body.contains("1234567890"));
    assert!(
        !row.attributes
            .source_tag
            .as_ref()
            .unwrap()
            .contains("1234567890")
    );
    core.forget(target, &[row.attributes.input_id], &Cancel::new())
        .unwrap();
    drop(core);
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    let mut client = Arc::try_unwrap(client).ok().unwrap();
    client.transport = Some((server.client.clone(), registry));
    let mut later = Upload::start(&lease, Arc::new(client), None).await.unwrap();
    let pending = later.local(Some(&ledger)).unwrap();
    let mut report = Report::default();
    later
        .send(&mut ledger, &pending, &confirmed, &mut report)
        .await
        .unwrap();
    assert_eq!(
        (report.saved, report.duplicates, report.rejected),
        (0, 0, 1)
    );
    drop(later);
    server.shutdown().await.unwrap();
    let Storage::Available { core, .. } = Storage::open(&a) else {
        panic!("server storage")
    };
    assert_eq!(memories(&core, target).len(), saved - 1);
    let Storage::Available { core, .. } = Storage::open(&b) else {
        panic!("terminal storage")
    };
    let original = memories(&core, source);
    assert_eq!(original.len(), 257);
    for (index, row) in original.iter().enumerate() {
        assert_eq!(
            ledger
                .contains(Uuid::from_bytes(*row.attributes.input_id.as_bytes()))
                .unwrap(),
            index != 0
        );
    }
}

fn memories(core: &memnive_core::Core, scope: ScopeId) -> Vec<memnive_core::ExportedMemory> {
    let mut rows = Vec::new();
    let mut after = None;
    loop {
        let page = core
            .export_memories(scope, 100, after, &Cancel::new())
            .unwrap();
        rows.extend(page.memories);
        after = page.next;
        if after.is_none() {
            return rows;
        }
    }
}
