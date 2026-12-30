use super::*;

#[tokio::test]
async fn relay_v3_carries_persona_session_options() {
    assert_eq!(version().relay, 3);
    // The TCP handshake compares the entire contract, including output schemas.
    assert_eq!(
        version().contract,
        "a9aa621ce32dce7d3b7a78efd453b97c8c7509c94db089f2b35e24290ff94b01"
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
