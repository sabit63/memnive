use super::*;
use crate::cli_args::{Cli, Command};
use clap::Parser;
use memnive::ipc::{LocalListener, LocalStream};
use memnive_protocol::frame::encode_frame;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn admin_invocation<'a>(home: &Path, args: impl IntoIterator<Item = &'a str>) -> Invocation {
    let Command::Admin(action) = Cli::try_parse_from(args).unwrap().command else {
        unreachable!()
    };
    invocation::admin(home, action).unwrap_or_else(|err| panic!("{}", err.message))
}

async fn listener(home: &Path) -> LocalListener {
    let paths = PlatformPaths::for_home(home).unwrap();
    let lease = WorkerLease::acquire(&paths).unwrap();
    LocalListener::bind(Arc::new(lease)).await.unwrap()
}

async fn receive(peer: &mut dyn LocalStream) -> Value {
    let size = peer.read_u32().await.unwrap();
    let mut frame = vec![0; size as usize];
    peer.read_exact(&mut frame).await.unwrap();
    serde_json::from_slice(&frame).unwrap()
}

#[tokio::test]
async fn existing_hello_handles_shutdown_during_the_handshake() {
    let home = tempfile::tempdir().unwrap();
    let mut listener = listener(home.path()).await;
    let disconnect = async {
        let mut peer = listener.accept().await.unwrap();
        assert_eq!(receive(&mut *peer).await["method"], "system.hello");
    };
    let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
    let (client, ()) = tokio::join!(existing_hello(&endpoint, "system-read"), disconnect);
    assert!(client.unwrap().is_none());
}

async fn unknown_provider_test(home: &Path) -> Invocation {
    let Command::Provider(action) =
        Cli::try_parse_from(["memnive", "provider", "test", "unknown", "--json"])
            .unwrap()
            .command
    else {
        unreachable!()
    };
    invocation::provider(home, action)
        .await
        .continue_value()
        .unwrap()
        .unwrap_or_else(|error| panic!("{}", error.message))
}

#[tokio::test]
async fn provider_test_forwards_unknown_id_without_credentials() {
    let home = tempfile::tempdir().unwrap();
    let invocation = unknown_provider_test(home.path()).await;
    let mut listener = listener(home.path()).await;
    let worker = async {
        let mut peer = listener.accept().await.unwrap();
        let hello = receive(&mut *peer).await;
        let accepted = json!({"jsonrpc":"2.0", "id":hello["id"], "result":{"protocolVersion":1, "connectionKind":"global-admin"}});
        peer.write_all(&encode_frame(&accepted).unwrap())
            .await
            .unwrap();
        let lookup = receive(&mut *peer).await;
        assert_eq!(lookup["method"], "admin.provider.credentials");
        let credentials = json!({"jsonrpc":"2.0","id":lookup["id"],"result":{"ok":true,"requestId":lookup["requestId"],"value":{"providers":[],"generationModels":[]}}});
        peer.write_all(&encode_frame(&credentials).unwrap())
            .await
            .unwrap();
        let request = receive(&mut *peer).await;
        assert_eq!(request["method"], "admin.provider.test");
        assert_eq!(request["params"], json!({"providerId":"unknown"}));
        assert!(request.get("credential").is_none());
        let missing = json!({"jsonrpc":"2.0", "id":request["id"], "error":{"code":-32000, "message":"Provider not found", "data":{"code":"NOT_FOUND", "retryable":false}}});
        let (_, issues, status) = checked_reply("admin.provider.test", &missing).unwrap();
        assert_eq!(issues[0]["code"], "NOT_FOUND");
        assert_eq!(status, 2);
        peer.write_all(&encode_frame(&missing).unwrap())
            .await
            .unwrap();
    };
    let (status, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run(Ok(invocation)), worker)
    })
    .await
    .unwrap();
    assert_eq!(status, 2);
}

#[tokio::test]
async fn scope_lookup_prefers_ids_across_pages_and_only_uses_names_as_fallback() {
    let first = "01900000-0000-4000-8000-000000000001";
    let second = "01900000-0000-4000-8000-000000000002";
    let scopes = cli_setup::list_scopes(&mut async |method, input| {
        assert_eq!(method, "admin.scope.list");
        if input == json!({}) {
            Ok(json!({"items":[{"scopeId":first,"name":second}],"nextCursor":"next"}))
        } else {
            assert_eq!(input, json!({"cursor":"next"}));
            Ok(json!({"items":[{"scopeId":second,"name":"project","aliases":[{"kind":"displayName","value":"other"}]}]}))
        }
    }).await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let unknown = "01900000-0000-4000-8000-000000000003";
    for (argument, expected) in [
        (second, Some(second)),
        ("project", Some(second)),
        (unknown, Some(unknown)),
        ("other", None),
    ] {
        let mut inv =
            admin_invocation(home.path(), ["memnive", "admin", "scope", "show", argument]);
        assert_eq!(inv.unresolved_scope, Some("scopeId"));
        let resolved = apply_scope(&mut inv, &scopes, "request");
        match expected {
            Some(expected) => {
                assert_eq!(resolved, Ok(()));
                assert_eq!(inv.input["scopeId"], expected);
            }
            None => assert_eq!(resolved, Err(2)),
        }
    }
}

#[test]
fn scope_create_log_of_resolves_the_knowledge_scope_by_name_or_id() {
    let home = tempfile::tempdir().unwrap();
    let id = "01900000-0000-4000-8000-000000000001";
    let scopes = [json!({"scopeId":id,"name":"project"})];
    let create = ["memnive", "admin", "scope", "create"];
    for argument in ["project", id] {
        let mut inv = admin_invocation(
            home.path(),
            create.into_iter().chain(["--log-of", argument]),
        );
        assert_eq!(inv.unresolved_scope, Some("logOf"));
        apply_scope(&mut inv, &scopes, "request").unwrap();
        assert_eq!(inv.input, json!({"logOf":id}));
        assert!(contract::operation_input(&inv.method, &inv.input));
    }
    let input = json!({"logOf":id});
    let inv = admin_invocation(
        home.path(),
        create.into_iter().chain(["--input", &input.to_string()]),
    );
    assert_eq!(inv.unresolved_scope, None);
    assert_eq!(inv.input, input);

    for input in [
        json!({"logOf":"project","paths":[]}),
        json!({"logOf":"project","allowCapture":true}),
    ] {
        let input = input.to_string();
        let Command::Admin(action) =
            Cli::try_parse_from(create.into_iter().chain(["--input", input.as_str()]))
                .unwrap()
                .command
        else {
            unreachable!()
        };
        let Err(error) = invocation::admin(home.path(), action) else {
            panic!("logOf with other fields should fail");
        };
        assert_eq!(error.message, "Pass only logOf to create a log Scope.");
    }
}

#[test]
fn purge_time_flags_build_the_requested_period() {
    let home = tempfile::tempdir().unwrap();
    let from = "2026-10-01T00:00:00+09:00";
    let to = "2026-11-01T00:00:00+09:00";
    for (flags, period) in [
        (vec!["--from", from], json!({"from":from})),
        (vec!["--to", to], json!({"to":to})),
        (
            vec!["--from", from, "--to", to],
            json!({"from":from,"to":to}),
        ),
    ] {
        let args = [
            "memnive",
            "admin",
            "data",
            "purge",
            "--scope",
            "archive",
            "--dry-run",
        ];
        let inv = admin_invocation(home.path(), args.into_iter().chain(flags));
        assert_eq!(inv.input["period"], period);
    }
}

#[tokio::test]
async fn knowledge_delete_checks_the_name_and_sends_only_the_id() {
    let home = tempfile::tempdir().unwrap();
    let id = "01900000-0000-4000-8000-000000000001";
    let scopes = [json!({"scopeId":id,"name":"project"})];
    for (argument, confirmation, accepted) in [
        ("project", "project", true),
        (id, "project", true),
        (id, id, false),
    ] {
        let mut inv = admin_invocation(
            home.path(),
            [
                "memnive",
                "admin",
                "knowledge",
                "delete",
                "--scope",
                argument,
                "--confirm",
                confirmation,
            ],
        );
        assert_eq!(inv.method, "admin.knowledge.delete");
        apply_scope(&mut inv, &scopes, "request").unwrap();
        assert_eq!(
            inv.confirmation.as_ref().unwrap().accepts(None, false),
            accepted
        );
        complete_exact_confirmation(&inv.confirmation, &mut inv.input);
        assert_eq!(inv.input, json!({"scopeId":id,"confirmedName":"project"}));
        assert!(contract::operation_input(&inv.method, &inv.input));
    }
    // Without --confirm the name has to be typed.
    let mut inv = admin_invocation(
        home.path(),
        ["memnive", "admin", "knowledge", "delete", "--scope", id],
    );
    apply_scope(&mut inv, &scopes, "request").unwrap();
    let confirmation = inv.confirmation.unwrap();
    assert!(!confirmation.accepts(None, false));
    assert_eq!(
        confirmation.prompt(),
        "Type project to delete this Scope's knowledge and turn generation off"
    );
    assert!(confirmation.accepts(Some("project"), true));
}
