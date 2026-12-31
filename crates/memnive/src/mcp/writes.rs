use super::{McpServer, reference};
use crate::{
    capture::capture_keys,
    history::chunks,
    keys::{self, MemoryKeyStore},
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
            .and_then(crate::host::direction_action)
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
            .map_err(|_| key_unavailable(request))?;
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
        if let Some(id) = input["idempotencyKey"].as_str() {
            if input["scope"]
                .as_str()
                .is_some_and(|name| !crate::scope_host::is_work_scope(name))
            {
                return Err(ref_error(
                    request,
                    "Persona notes do not support idempotencyKey. Omit idempotencyKey to save a note.",
                ));
            }
            let home = self.home.clone();
            let id = id.to_owned();
            let digest = tokio::task::spawn_blocking(move || {
                MemoryKeyStore::for_home(home)?.digest(
                    keys::FINGERPRINT_KEY,
                    format!("hookless-remember-v1\0{id}").as_bytes(),
                )
            })
            .await
            .map_err(|_| {
                super::failure(request, "INTERNAL", "Remember preparation failed.", false)
            })?
            .map_err(|_| key_unavailable(request))?;
            params["retryKey"] = crate::encoding::hex(&digest).into();
        }
        let keyed = params.get("retryKey").is_some();
        let value = match self.worker("memory.remember", params, request).await {
            Err(error) if keyed && error["error"]["code"] == "INVALID_ARGUMENT" => {
                return Err(keyed_remember_error(error, request));
            }
            result => result?,
        };
        Ok(json!({"status":"stored","stored":true,"ref":memory_ref(&value["id"])}))
    }

    pub(super) async fn capture(&mut self, input: &Value, request: &str) -> Result<Value, Value> {
        let paired = input["action"] == "capture_turn";
        // Do not forward a message to a remote Worker while capture is disabled.
        let session = self.session(request).await?;
        if session["capture"] != true {
            let skipped = if session.get("captureScope").is_none() {
                self.capture_scope_unset(request)?
            } else {
                json!({"status":"skipped","stored":false,"reason":"captureOff"})
            };
            return Ok(if paired {
                json!({"user":skipped,"assistant":skipped})
            } else {
                skipped
            });
        }
        let home = self.home.clone();
        let source = self.tool_source.clone();
        let input = input.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let keys = capture_keys(&MemoryKeyStore::for_home(&home)?)?;
            Ok::<_, std::io::Error>(prepare_capture(&keys, source.as_deref(), &input))
        })
        .await
        .map_err(|_| super::failure(request, "INTERNAL", "Capture preparation failed.", false))?
        .map_err(|_| key_unavailable(request))?;
        let (first, second) = prepared.map_err(|message| ref_error(request, message))?;
        let Some(second) = second else {
            return self.send_capture(first, request).await;
        };
        let failed = |failure: Value| json!({"status":"failed","error":failure["error"]});
        let user = self.send_capture(first, request).await?;
        if user["status"] == "skipped"
            && matches!(
                user["reason"].as_str(),
                Some("captureOff" | "captureScopeUnset")
            )
        {
            return Ok(json!({"user":user,"assistant":user}));
        }
        let assistant = self
            .send_capture(second, request)
            .await
            .unwrap_or_else(failed);
        Ok(json!({"user":user,"assistant":assistant}))
    }

    async fn send_capture(&mut self, params: Value, request: &str) -> Result<Value, Value> {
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

fn keyed_remember_error(mut failure: Value, request: &str) -> Value {
    let message = &mut failure["error"]["message"];
    let Some(text) = message.as_str() else {
        return failure;
    };
    let normalized = text.replace(['`', '\'', '"', ':'], "").to_ascii_lowercase();
    if [
        "unknown field retrykey",
        "unsupported field retrykey",
        "unexpected field retrykey",
        "unknown property retrykey",
        "unsupported retrykey",
        "retrykey is not supported",
        "retrykey is unsupported",
    ]
    .iter()
    .any(|phrase| normalized.contains(phrase))
    {
        return super::failure(
            request,
            "FAILED_PRECONDITION",
            "This Worker does not support idempotencyKey. Update and restart the Worker.",
            false,
        );
    }
    // Older strict schemas return the same error as other invalid inputs.
    if text == "Invalid Worker memory parameters" {
        *message =
            format!("{text}. If the Worker predates idempotencyKey, update and restart it.").into();
    }
    failure
}

// Build all masked Worker parameters before sending either half of a turn.
// A second chunk means the redacted text no longer fits in one capture.
fn prepare_capture(
    keys: &chunks::Keys,
    source: Option<&str>,
    input: &Value,
) -> Result<(Value, Option<Value>), &'static str> {
    let conversation = input["conversationId"]
        .as_str()
        .expect("validated capture field");
    let prepare = |speaker: &str, message: &str, field: &str| {
        let chunks = chunks::prepare(
            keys,
            source.unwrap_or(crate::capture::HTTP_SOURCE),
            conversation,
            message,
            speaker,
            input[field].as_str().expect("validated capture field"),
        );
        let chunk = match chunks.as_slice() {
            [chunk] => chunk,
            [] => return Err("Capture content is empty after redaction."),
            _ => {
                return Err("Capture content exceeds 1,048,576 UTF-16 code units after redaction.");
            }
        };
        let mut params = json!({
            "session":chunk.session, "event":chunk.event,
            "speaker":chunk.speaker, "body":chunk.content,
        });
        if let Some(source) = source {
            params["sourceTag"] = json!(source);
        }
        if let Some(at) = input.get("observedAt") {
            params["occurredAt"] = at.clone();
        }
        Ok(params)
    };
    if input["action"] == "capture_turn" {
        // The event digest includes speaker, so a turn ID is also the
        // matching single-message ID for each role.
        let turn = input["turnId"].as_str().expect("validated capture field");
        let user = prepare("user", turn, "prompt")?;
        let assistant = prepare("assistant", turn, "reply")?;
        Ok((user, Some(assistant)))
    } else {
        let message = input["messageId"].as_str().unwrap_or_default();
        Ok((
            prepare(
                input["speaker"].as_str().expect("validated capture field"),
                message,
                "content",
            )?,
            None,
        ))
    }
}

#[test]
fn empty_capture_content_is_distinct_from_oversized_content() {
    let keys = chunks::Keys {
        fingerprint: [0; 32],
        redaction: [0; 32],
    };
    for input in [
        json!({"action":"capture","conversationId":"chat","speaker":"user","content":""}),
        json!({"action":"capture_turn","conversationId":"chat","turnId":"one","prompt":"hello","reply":""}),
    ] {
        assert_eq!(
            prepare_capture(&keys, None, &input).unwrap_err(),
            "Capture content is empty after redaction."
        );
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

fn key_unavailable(request: &str) -> Value {
    super::failure(
        request,
        "FAILED_PRECONDITION",
        "Memory protection key is unavailable.",
        false,
    )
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
        let context = input.get("query").is_some();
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
        .map_err(|_| key_unavailable(request))?;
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
