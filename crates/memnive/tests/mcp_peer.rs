//! Route MCP calls through the framed client and a dispatcher without a socket.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) async fn tool(
    home: &Path,
    host: crate::hook::Host,
    name: &str,
    input: Value,
    mut dispatch: impl FnMut(&Value) -> Value,
) -> Value {
    let mut mcp = tests::server_without_worker(home);
    mcp.hello = json!({"client":{"kind":"mcp","adapterId":host.source()}});
    let (client, mut peer) = WorkerIpcClient::test_pair();
    mcp.client = Some(Connection {
        client,
        generation: "a".repeat(32),
        session: None,
    });
    let serve = async {
        loop {
            let size = peer.read_u32().await.unwrap();
            let mut bytes = vec![0; size as usize];
            peer.read_exact(&mut bytes).await.unwrap();
            let reply = dispatch(&serde_json::from_slice(&bytes).unwrap());
            peer.write_all(&memnive_protocol::frame::encode_frame(&reply).unwrap())
                .await
                .unwrap();
        }
    };
    tokio::select! {
        reply = mcp.call_tool(name, input) => reply,
        () = serve => unreachable!(),
    }
}

#[test]
fn mcp_uses_shared_save_guidance() {
    assert!(tools::instructions(false).contains(save_criteria!()));
}
