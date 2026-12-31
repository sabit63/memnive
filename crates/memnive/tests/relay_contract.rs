use super::*;

#[tokio::test]
async fn relay_v3_carries_persona_session_options() {
    assert_eq!(version().relay, 3);
    // The TCP handshake compares the entire contract, including output schemas.
    assert_eq!(
        version().contract,
        "61faa92de9d163be635a25827ea2d51a5b0d9f9be00e6c826c9277ea68b68552"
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
    let (_home, mut link, mut peer) = test_link();
    let input = request("memory.remember", json!({"body":"hello"}));
    let lose_reply = async move {
        let _: relay::Operation = read(&mut peer, 4096).await.unwrap();
        drop(peer);
    };
    let (reply, ()) = tokio::join!(link.forward(&input, "memory.remember"), lose_reply);
    let data = &reply.unwrap().value["error"]["data"];
    assert_eq!(data["values"]["kind"], "RelayWriteUnknown");
    assert_eq!(data["retryable"], false);
}
