use super::{McpServer, reference};
use crate::{
    capture::capture_keys, history::chunks, keys::MemoryKeyStore,
    presentation::mcp::values::memory_ref,
};
use serde_json::{Value, json};

impl McpServer {
    pub(super) async fn write_direction(
        &mut self,
        input: &Value,
        request: &str,
    ) -> Result<Value, Value> {
        let action = input["action"]
            .as_str()
            .and_then(|a| a.strip_prefix("persona_direction_"))
            .expect("validated direction action");
        let mut params = json!({
            "action":action,
            "expectedStateVersion":input["expectedStateVersion"],
            "expectedPersonaGeneration":input["expectedPersonaGeneration"],
        });
        if let Some(statement) = input["statement"].as_str() {
            let home = self.home.clone();
            let statement = statement.to_owned();
            let masked = tokio::task::spawn_blocking(move || {
                let keys = capture_keys(&MemoryKeyStore::for_home(&home)?)?;
                Ok::<_, std::io::Error>(keys.mask(&statement))
            })
            .await
            .map_err(|_| super::failure(request, "INTERNAL", "Persona preparation failed.", false))?
            .map_err(|_| {
                super::failure(
                    request,
                    "FAILED_PRECONDITION",
                    "Memory protection key is unavailable.",
                    false,
                )
            })?;
            if masked.chars().count() > 2000 {
                return Err(ref_error(
                    request,
                    "Learning direction exceeds 2,000 characters after redaction.",
                ));
            }
            params["statement"] = masked.into();
        }
        self.worker("persona.direction.update", params, request)
            .await
    }

    pub(super) async fn remember(&mut self, input: &Value, request: &str) -> Result<Value, Value> {
        let mut params = json!({"body":input["content"]});
        for (public, worker) in [
            ("observedAt", "occurredAt"),
            ("speaker", "speaker"),
            ("source", "sourceTag"),
        ] {
            if let Some(value) = input.get(public) {
                params[worker] = value.clone();
            }
        }
        if let Some(scope) = self.write_scope(input, request).await? {
            params["scope"] = scope;
        }
        let value = self.worker("memory.remember", params, request).await?;
        Ok(json!({"status":"stored","stored":true,"ref":memory_ref(&value["id"])}))
    }

    pub(super) async fn capture(&mut self, input: &Value, request: &str) -> Result<Value, Value> {
        // Do not forward a message to a remote Worker while capture is disabled.
        let session = self.session(request).await?;
        if session["capture"] != true {
            if session.get("captureScope").is_none() {
                return self.capture_scope_unset(request);
            }
            return Ok(json!({"status":"skipped","stored":false,"reason":"captureOff"}));
        }
        let home = self.home.clone();
        let conversation = input["conversationId"]
            .as_str()
            .expect("validated conversation ID")
            .to_owned();
        let message = input["messageId"].as_str().unwrap_or_default().to_owned();
        let speaker = input["speaker"]
            .as_str()
            .expect("validated speaker")
            .to_owned();
        let content = input["content"]
            .as_str()
            .expect("validated content")
            .to_owned();
        let source = self.tool_source.clone();
        let chunks = tokio::task::spawn_blocking(move || {
            let keys = capture_keys(&MemoryKeyStore::for_home(&home)?)?;
            // The host's message ID distinguishes identical messages in the event digest.
            Ok::<_, std::io::Error>(chunks::prepare(
                &keys,
                source.as_deref().unwrap_or(crate::capture::HTTP_SOURCE),
                &conversation,
                &message,
                &speaker,
                &content,
            ))
        })
        .await
        .map_err(|_| super::failure(request, "INTERNAL", "Capture preparation failed.", false))?
        .map_err(|_| {
            super::failure(
                request,
                "FAILED_PRECONDITION",
                "Memory protection key is unavailable.",
                false,
            )
        })?;
        let [chunk] = chunks.as_slice() else {
            return Err(ref_error(
                request,
                "Capture content exceeds 1,048,576 UTF-16 code units after redaction.",
            ));
        };
        let mut params = json!({"session":chunk.session, "event":chunk.event, "speaker":chunk.speaker, "body":chunk.content});
        if let Some(source) = &self.tool_source {
            params["sourceTag"] = json!(source);
        }
        if let Some(at) = input.get("observedAt") {
            params["occurredAt"] = at.clone();
        }
        let value = self.worker("memory.capture", params, request).await?;
        if value["reason"] == "captureScopeUnset" {
            return self.capture_scope_unset(request);
        }
        if value["stored"] == false {
            return Ok(value);
        }
        Ok(json!({"status":"stored","stored":true,"ref":memory_ref(&value["id"])}))
    }

    /// A capture Scope set at launch but missing from the Worker connection is
    /// unavailable, not unset: report it so the client does not drop the message.
    fn capture_scope_unset(&self, request: &str) -> Result<Value, Value> {
        if self.hello["memoryAccess"]["captureScope"].is_string() {
            return Err(super::failure(
                request,
                "FAILED_PRECONDITION",
                "The capture Scope set at launch is unavailable; check the diagnostics with memory_read session.",
                false,
            ));
        }
        Ok(json!({"status":"skipped","stored":false,"reason":"captureScopeUnset"}))
    }

    pub(super) async fn session(&mut self, request: &str) -> Result<&Value, Value> {
        if self.open(request).await?.session.is_none() {
            let value = self
                .read_worker("session.get", json!({}), request, None)
                .await?;
            self.open(request).await?.session = Some(value);
        }
        Ok(self
            .open(request)
            .await?
            .session
            .as_ref()
            .expect("Worker session loaded"))
    }

    pub(super) async fn write_scope(
        &mut self,
        input: &Value,
        request: &str,
    ) -> Result<Option<Value>, Value> {
        let Some(name) = input["scope"].as_str() else {
            return Ok(None);
        };
        let work;
        let session = if self.persona_mcp() && crate::scope_host::is_work_scope(name) {
            work = self
                .read_worker("session.get", json!({"workOnly":true}), request, None)
                .await?;
            &work
        } else {
            self.session(request).await?
        };
        resolve_scope(
            session["writeScopes"]
                .as_array()
                .expect("validated scopes")
                .iter(),
            name,
            request,
        )
        .map(Some)
    }
}

pub(super) fn forget_scopes(session: &Value) -> impl Iterator<Item = &Value> + Clone {
    session["writeScopes"]
        .as_array()
        .expect("validated scopes")
        .iter()
        .chain(session.get("captureScope"))
        .chain(session.get("personaConversation"))
}

pub(super) fn resolve_scope<'a>(
    scopes: impl Iterator<Item = &'a Value> + Clone,
    name: &str,
    request: &str,
) -> Result<Value, Value> {
    if let Some(scope) = scopes.clone().find(|scope| scope["name"] == name) {
        return Ok(scope["id"].clone());
    }
    let available: Vec<_> = scopes.map(|scope| &scope["name"]).collect();
    Err(super::failure(
        request,
        "INVALID_ARGUMENT",
        &format!(
            "Unknown Scope name {}. Available names: {}.",
            json!(name),
            json!(available)
        ),
        false,
    ))
}

pub(super) fn ref_error(request: &str, message: &str) -> Value {
    super::failure(request, "INVALID_ARGUMENT", message, false)
}

pub(super) fn target(value: &Value, request: &str) -> Result<Value, Value> {
    reference::parse(value)
        .map(|reference| json!({"ref":reference}))
        .map_err(|message| ref_error(request, message))
}

impl McpServer {
    // Keep raw IDs and unmasked text off both IPC and the relay. A fingerprint
    // of the original pair distinguishes edits even when masking hides them.
    pub(super) async fn http_persona(
        &mut self,
        input: &Value,
        request: &str,
    ) -> Result<Value, Value> {
        let home = self.home.clone();
        let context = input["action"] == "persona_context";
        let input = input.clone();
        let mut params = tokio::task::spawn_blocking(move || {
            let keys = capture_keys(&MemoryKeyStore::for_home(&home)?)?;
            let session = keys.session_digest(
                input["conversationId"]
                    .as_str()
                    .expect("validated conversation ID"),
            );
            let turn = keys.digest(&json!(["http-turn-v1", session, input["turnId"]]));
            let mut params = json!({"session":session, "turn":turn});
            let mask = |field: &str| keys.mask(input[field].as_str().expect("validated text"));
            if context {
                params["query"] = mask("query").into();
                if let Some(mode) = input.get("contextMode") {
                    params["contextMode"] = mode.clone();
                }
            } else {
                params["fingerprint"] = keys
                    .digest(&json!([
                        "http-pair-v1",
                        turn,
                        input["prompt"],
                        input["reply"]
                    ]))
                    .into();
                params["prompt"] = mask("prompt").into();
                params["reply"] = mask("reply").into();
                if let Some(ticket) = input.get("contextTicket") {
                    params["contextTicket"] = ticket.clone();
                }
                if let Some(at) = input.get("observedAt") {
                    params["occurredAt"] = at.clone();
                }
            }
            Ok::<_, std::io::Error>(params)
        })
        .await
        .map_err(|_| super::failure(request, "INTERNAL", "Persona preparation failed.", false))?
        .map_err(|_| {
            super::failure(
                request,
                "FAILED_PRECONDITION",
                "Memory protection key is unavailable.",
                false,
            )
        })?;
        if context {
            self.worker("persona.http-context", params, request).await
        } else {
            if let Some(source) = &self.tool_source {
                params["sourceTag"] = json!(source);
            }
            let mut value = self.worker("persona.http-turn", params, request).await?;
            value["status"] = json!("stored");
            value["stored"] = json!(true);
            Ok(value)
        }
    }
}
