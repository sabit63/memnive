use super::*;

#[tokio::test]
async fn relay_v3_carries_persona_session_options() {
    assert_eq!(version().relay, 3);
    // The TCP handshake compares the entire contract, including output schemas.
    assert_eq!(
        version().contract,
        "277fdeb2a96110ab20e2e88add0f0d9ca38731b20592173da964f363c7403518"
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
