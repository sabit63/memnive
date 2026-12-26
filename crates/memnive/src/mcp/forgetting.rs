//! Resolve the original refs again before sending the Worker's confirmation.
use super::{McpServer, failure, reference, writes};
use crate::presentation::mcp::values::memory_ref;
use serde_json::{Value, json};
use uuid::Uuid;

const PREVIEW_AGAIN: &str = "Run memory_forget preview again with the original refs and Scope, then review the new targets.";
const INVALID_CONFIRMATION: &str =
    "Invalid confirmation. Use the confirmation returned by preview.";
const KNOWLEDGE_REBUILT_NOTICE: &str = "Claims supported by these Memories, and Topics/Entities in their extraction sections, will be deleted. Remaining Claims are kept; Topics and Entities in those sections are rebuilt from them only when knowledge generation is enabled, and deleted Claims shared with surviving Memories are not automatically restored.";

impl McpServer {
    pub(super) async fn forget(&mut self, input: &Value, request: &str) -> Result<Value, Value> {
        let execute = input["action"] == "execute";
        let confirmation =
            if execute {
                Some(parse_confirmation(&input["confirmation"]).ok_or_else(|| {
                    failure(request, "INVALID_ARGUMENT", INVALID_CONFIRMATION, false)
                })?)
            } else {
                None
            };
        let targets = input["refs"]
            .as_array()
            .expect("validated refs")
            .iter()
            .map(|reference| writes::target(reference, request))
            .collect::<Result<Vec<_>, _>>()?;
        let mut params = json!({"mode":"preview","targets":targets});
        // Looking up a work Scope must not drain a pending persona turn
        // between preview and execution.
        let work = if self.persona_mcp()
            && input["scope"]
                .as_str()
                .is_none_or(crate::scope_host::is_work_scope)
        {
            Some(
                self.read_worker("session.get", json!({"workOnly":true}), request, None)
                    .await?,
            )
        } else {
            None
        };
        if let Some(name) = input["scope"].as_str() {
            let session = match &work {
                Some(session) => session,
                None => self.session(request).await?,
            };
            params["scope"] = writes::resolve_scope(writes::forget_scopes(session), name, request)?;
        }
        let preview_request = if execute {
            Uuid::now_v7().to_string()
        } else {
            request.to_owned()
        };
        let preview = self.worker("memory.forget", params, &preview_request).await;
        let preview = if execute {
            preview.map_err(explain)?
        } else {
            preview?
        };
        let items = preview["items"]
            .as_array()
            .expect("validated preview items");

        if let Some(confirmation) = confirmation {
            let ids: Vec<_> = items.iter().map(|item| &item["id"]).collect();
            let params = json!({"mode":"execute","scope":preview["scope"],"ids":ids,"confirmation":confirmation});
            let value = self
                .worker("memory.forget", params, request)
                .await
                .map_err(explain)?;
            let forgotten: Vec<_> = value["ids"]
                .as_array()
                .expect("validated forgotten IDs")
                .iter()
                .map(memory_ref)
                .collect();
            return Ok(json!({"forgotten":forgotten}));
        }
        let session = match &work {
            Some(session)
                if writes::forget_scopes(session).any(|scope| scope["id"] == preview["scope"]) =>
            {
                session
            }
            _ => self.session(request).await?,
        };
        let scope_name = writes::forget_scopes(session)
            .find(|scope| scope["id"] == preview["scope"])
            .map(|scope| &scope["name"])
            .ok_or_else(|| {
                failure(
                    request,
                    "SCOPE_DENIED",
                    "The preview Scope is no longer available for forgetting.",
                    false,
                )
            })?;
        let issued = crate::api::timestamp(&preview["confirmation"]["issuedAt"])
            .expect("validated confirmation time");
        let hmac = preview["confirmation"]["hmac"]
            .as_str()
            .expect("validated confirmation MAC");
        let call = json!({"name":"memory_forget","arguments":{
            "action":"execute","refs":input["refs"],"scope":scope_name,"confirmation":format!("{issued}.{hmac}")
        }});
        let items: Vec<_> = items
            .iter()
            .map(|item| json!({"ref":memory_ref(&item["id"]),"excerpt":item["excerpt"]}))
            .collect();
        let notices: Vec<_> = preview["notices"]
            .as_array()
            .expect("validated notices")
            .iter()
            .map(|notice| match notice["code"].as_str().unwrap_or_default() {
                "PERSONA_NOTES" => {
                    "Forgetting persona notes leaves the original conversation intact.".to_owned()
                }
                "KNOWLEDGE_REBUILT" => KNOWLEDGE_REBUILT_NOTICE.to_owned(),
                "PERSONA_TURNS" => {
                    let counts = &notice["values"];
                    format!(
                        "The original persona will forget both the utterance and reply for {}. This removes {}, {} and {}.",
                        count(&counts["turns"], "linked turn"), count(&counts["beliefs"], "belief"),
                        count(&counts["links"], "belief or value link"), count(&counts["traces"], "trace")
                    )
                }
                "PERSONA_CONVERSATION" => {
                    let counts = &notice["values"];
                    format!(
                        "The persona will forget the messages shown here. Each complete turn includes both the utterance and reply. This removes {}, {}, {} and {}. The same conversation in work logs and all persona notes will remain.",
                        count(&counts["turns"], "turn"), count(&counts["beliefs"], "belief"),
                        count(&counts["links"], "belief or value link"), count(&counts["traces"], "trace")
                    )
                }
                "PERSONA_PENDING" => format!(
                    "For {}, neither the utterance nor the reply will reach the persona.",
                    count(&notice["values"]["turns"], "pending turn")
                ),
                "PERSONA_UNAVAILABLE" => format!(
                    "The persona copy could not be reached for {}. The selected work Memories can still be forgotten.",
                    count(&notice["values"]["turns"], "turn")
                ),
                _ => "The Worker reported an additional notice about forgetting these Memories.".to_owned(),
            })
            .collect();
        Ok(json!({"scope":scope_name,"items":items,"notices":notices,"nextCalls":[call]}))
    }
}

// The Worker reports durable admission through the existing RPC envelope.
// Keep both MCP tools' structured results limited to confirmed work deletions.
pub(super) fn accepted(tool: &str, input: &Value, error: &Value) -> Option<Value> {
    let detail = &error["error"];
    if detail["code"] != "FAILED_PRECONDITION"
        || detail["reason"] != "CAPTURE_DELIVERY_FAILED"
        || detail["details"]["kind"] != "ForgettingAccepted"
    {
        return None;
    }
    let result = json!({"mode":"execute","ids":detail["details"]["ids"]});
    if !memnive_protocol::contract::operation_output("memory.forget", &result) {
        return None;
    }
    let refs = result["ids"]
        .as_array()?
        .iter()
        .map(memory_ref)
        .collect::<Vec<_>>();
    let value = match tool {
        "memory_forget" if input["action"] == "execute" => json!({"forgotten":refs}),
        "memory_admin" if input["action"] == "memory.forget" && input["mode"] == "execute" => {
            result
        }
        _ => return None,
    };
    let text = crate::presentation::mcp::forget::render(
        &json!({"forgotten":refs,"notices":[detail["message"]]}),
        6000,
    );
    Some(json!({"isError":false,"content":[{"type":"text","text":text}],"structuredContent":value}))
}

fn count(n: &Value, noun: &str) -> String {
    let suffix = if *n == 1 { "" } else { "s" };
    format!("{n} {noun}{suffix}")
}

fn parse_confirmation(value: &Value) -> Option<Value> {
    let (millis, hmac) = value.as_str()?.split_once('.')?;
    let issued = reference::parse_date(millis)?;
    Some(json!({"issuedAt":issued,"hmac":hmac}))
}

fn explain(mut error: Value) -> Value {
    if error["error"]["reason"] == "CONFIRMATION_REQUIRED"
        || matches!(
            error["error"]["code"].as_str(),
            Some("SCOPE_DENIED" | "NOT_FOUND")
        )
    {
        error["error"]["message"] = json!(PREVIEW_AGAIN);
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_accepts_the_epoch() {
        let hmac = "a".repeat(64);
        assert_eq!(
            parse_confirmation(&json!(format!("0.{hmac}"))),
            Some(json!({"issuedAt":"1970-01-01T00:00:00.000Z","hmac":hmac})),
        );
    }

    #[test]
    fn knowledge_rebuilt_notice_explains_deletion_rebuild_and_shared_claims() {
        assert!(KNOWLEDGE_REBUILT_NOTICE.contains("Claims supported by these Memories"));
        assert!(KNOWLEDGE_REBUILT_NOTICE.contains("Topics/Entities in their extraction sections"));
        assert!(KNOWLEDGE_REBUILT_NOTICE.contains("Remaining Claims are kept"));
        assert!(KNOWLEDGE_REBUILT_NOTICE.contains("only when knowledge generation is enabled"));
        assert!(
            KNOWLEDGE_REBUILT_NOTICE
                .contains("shared with surviving Memories are not automatically restored")
        );
    }
}
