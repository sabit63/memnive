use super::*;

#[tokio::test]
async fn relay_v3_carries_persona_session_options() {
    assert_eq!(version().relay, 3);
    // The TCP handshake compares the entire contract, including output schemas.
    assert_eq!(
        version().contract,
        "fdcbc9ef2dfc33855e756190ea19792bb6852ac7e1960d5e0aaf7bec750b3a40"
    );
    use memnive_protocol::relay::{CaptureReply, CaptureRequest};
    let context = CaptureRequest::PersonaContext {
        persona_id: Some("yuki".into()),
        generation: "generation".into(),
        turn: "turn".into(),
        identity: "session".into(),
        query: "question".into(),
        budget_ms: 900,
    };
    assert_eq!(
        json!(context),
        json!({
            "type":"personaContext", "personaId":"yuki", "generation":"generation",
            "turn":"turn", "identity":"session", "query":"question", "budgetMs":900
        })
    );
    assert_eq!(
        json!(CaptureReply::PersonaNotFound),
        json!({"type":"personaNotFound"})
    );
    let (_home, mut link, mut peer) = test_link();
    let input = request("session.get", json!({"workOnly":true}));
    let session =
        json!({"readScopes":[],"writeScopes":[],"capture":false,"readOnly":true,"diagnostics":[]});
    let wire = forwarded(&mut link, &mut peer, &input, session).await;
    assert_eq!(wire["params"], json!({"workOnly":true}));
}

#[tokio::test]
async fn direction_calls_never_cross_a_persona_disabled_link() {
    let (_home, mut link, _peer) = test_link();
    let inputs: Value =
        serde_json::from_str(include_str!("../src/worker/operation_inputs.json")).unwrap();
    for method in ["persona.direction.show", "persona.direction.update"] {
        let input = request(method, inputs[method].clone());
        let reply = timeout(Duration::from_secs(1), link.forward(&input, method))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.value["error"]["data"]["code"], "SCOPE_DENIED");
    }
}

fn persona_link() -> (tempfile::TempDir, Link, tokio::io::DuplexStream) {
    let (home, mut link, peer) = test_link();
    link.set_test_hello(Hello {
        request: request(
            "system.hello",
            json!({
                "client":{"kind":"mcp","adapterId":"codex"}, "projectPath":home.path()
            }),
        ),
        path: None,
        remote: None,
    });
    (home, link, peer)
}

#[tokio::test]
async fn direction_is_masked_and_sized_before_relay_dispatch() {
    let (_home, mut link, mut peer) = persona_link();
    let method = "persona.direction.update";
    let mut input = request(
        method,
        json!({
            "action":"set","expectedStateVersion":0,"expectedPersonaGeneration":Uuid::new_v4(),
            "statement":"  TOKEN=abc123; # dev"
        }),
    );
    let receive = async { read::<relay::Operation>(&mut peer, 4096).await.unwrap() };
    let wire = timeout(HANDSHAKE, async {
        tokio::select! {
            frame = receive => frame.request,
            result = link.forward(&input,method) => panic!("{}", result.unwrap().value),
        }
    })
    .await
    .unwrap();
    assert!(!wire.to_string().contains("abc123"));
    assert!(
        wire["params"]["statement"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:structured:")
    );

    let (_home, mut link, _peer) = persona_link();
    input["params"]["statement"] = json!(format!("{}\nTOKEN=abc123", "x".repeat(1980)));
    let reply = timeout(HANDSHAKE, link.forward(&input, method))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.value["error"]["data"]["code"], "INVALID_ARGUMENT");
}

#[tokio::test]
async fn relay_only_retries_unavailability_before_a_write() {
    for (state, kind, retryable) in [
        ("unreachable", "UpstreamUnavailable", true),
        ("incompatible", "RelayIncompatible", false),
        ("rejected", "RelayRejected", false),
    ] {
        let error = client::failure(&client::status(state));
        assert_eq!(error.values.unwrap()["kind"], kind);
        assert_eq!(error.retryable, retryable);
    }
    for (method, params) in [
        ("memory.remember", json!({"body":"hello"})),
        (
            "persona.http-context",
            json!({"session":"a".repeat(64),"turn":"b".repeat(64),"query":"hello"}),
        ),
    ] {
        assert_eq!(
            memnive_protocol::methods::relay_write(method),
            memnive_protocol::methods::RelayWrite::Always
        );
        let (_home, mut link, mut peer) = persona_link();
        let input = request(method, params);
        let lose_reply = async move {
            let _: relay::Operation = read(&mut peer, 4096).await.unwrap();
            drop(peer);
        };
        let (reply, ()) = tokio::join!(link.forward(&input, method), lose_reply);
        let data = &reply.unwrap().value["error"]["data"];
        assert_eq!(data["values"]["kind"], "RelayWriteUnknown");
        assert_eq!(data["retryable"], false);
    }
}
