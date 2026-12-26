//! Contract checks and connection state, shared by embedded and socket clients.
use crate::error::RpcError;
use crate::{object_keys, public_id};
use serde_json::{Value, json};

/// Worker callbacks for one session. The session handles RPC envelopes,
/// handshake ordering and operation grants. Implementations enforce the
/// operation's input contract and access to the requested resources.
pub trait Dispatcher {
    /// Establish connection state and return the result of `system.hello`.
    ///
    /// # Errors
    /// Return an [RpcError] if the requested connection cannot be established.
    fn hello(&mut self, input: &Value, request_id: &str) -> Result<Value, RpcError>;
    /// Whether this dispatcher handles the method. Defaults to registered operations.
    fn supports(&self, method: &str) -> bool {
        crate::methods::registered(method)
    }
    /// Handle an authorized method using the accepted hello result and client kind.
    ///
    /// # Errors
    /// Return an [RpcError] for invalid parameters, denied resources or execution failure.
    fn dispatch(
        &mut self,
        request: &Value,
        hello: &Value,
        client_kind: &str,
    ) -> Result<Value, RpcError>;
    /// Free resources associated with the accepted connection when the session closes.
    fn release(&mut self, _connection_id: &str) {}
    /// Whether to stop accepting requests after the current dispatch.
    fn should_close(&self) -> bool {
        false
    }
}

/// State of a single Worker connection. Start with [Session::default] and
/// call [Session::close] on teardown, even if a request marked it closed.
#[derive(Default)]
pub struct Session {
    hello: Option<Value>,
    client_kind: Option<String>,
    generation_changed: bool,
    /// When true, send any final response and tear down the connection.
    pub closed: bool,
}
impl Session {
    /// Reject the next well-formed request with a retryable transition error
    /// and require a new connection.
    pub fn invalidate_generation(&mut self) {
        self.generation_changed = true;
    }
    /// Stop processing and release the accepted connection at most once.
    pub fn close(&mut self, dispatcher: &mut impl Dispatcher) {
        self.closed = true;
        if let Some(hello) = self.hello.take() {
            dispatcher.release(hello["connectionId"].as_str().expect("validated hello"));
        }
    }
    /// Process one request, beginning with `system.hello`.
    /// Returns a JSON-RPC success or error response, or `None` if already
    /// closed. Check [Self::closed] after each response.
    pub fn receive(&mut self, request: &Value, dispatcher: &mut impl Dispatcher) -> Option<Value> {
        if self.closed {
            return None;
        }
        if !valid_request(request) {
            self.closed = true;
            return Some(
                RpcError::new("INVALID_ARGUMENT", -32600, "Invalid Request")
                    .response(&Value::Null, None),
            );
        }
        let id = request["id"].clone();
        let request_id = &request["requestId"];
        let method = request["method"].as_str().expect("validated request");
        let error = |mut error: RpcError| {
            if crate::methods::uses_memory_command_or_session_validation(method) {
                error.values.get_or_insert_with(|| Box::new(json!({})));
            }
            Some(error.response(&id, Some(request_id)))
        };
        if self.generation_changed {
            self.closed = true;
            let mut transition =
                RpcError::new("WORKER_UNAVAILABLE", -32004, "The worker is transitioning.");
            transition.retryable = true;
            transition.reason = Some("WORKER_TRANSITION_IN_PROGRESS");
            return error(transition);
        }
        if request.get("credential").is_some()
            && (self.client_kind.as_deref() != Some("cli")
                || !matches!(method, "admin.provider.add" | "admin.provider.test"))
        {
            return error(RpcError::new(
                "INVALID_ARGUMENT",
                -32602,
                "Credentials are only accepted for CLI provider configuration",
            ));
        }
        if self.hello.is_none() {
            if method != "system.hello" {
                self.closed = true;
                return error(RpcError::new(
                    "FAILED_PRECONDITION",
                    -32002,
                    "system.hello must be the first request",
                ));
            }
            if !valid_hello_input(&request["params"]) {
                self.closed = true;
                return error(RpcError::new(
                    "INVALID_ARGUMENT",
                    -32602,
                    "Invalid system.hello params",
                ));
            }
            match dispatcher.hello(
                &request["params"],
                request_id.as_str().expect("validated ID"),
            ) {
                Ok(hello)
                    if valid_hello_output(&hello)
                        && hello["connectionKind"] == request["params"]["connectionKind"] =>
                {
                    self.client_kind = request["params"]["client"]["kind"]
                        .as_str()
                        .map(str::to_owned);
                    self.hello = Some(hello.clone());
                    return Some(json!({"jsonrpc":"2.0","id":id,"result":hello}));
                }
                result => {
                    self.closed = true;
                    return error(result.err().unwrap_or_else(RpcError::internal));
                }
            }
        }
        if method == "system.hello" {
            return error(RpcError::new(
                "FAILED_PRECONDITION",
                -32600,
                "system.hello was already completed",
            ));
        }
        let hello = self.hello.as_ref().expect("completed hello");
        let kind = hello["connectionKind"].as_str().expect("validated kind");
        let client = self.client_kind.as_deref().expect("completed hello");
        if !dispatcher.supports(method) {
            return error(RpcError::new("NOT_FOUND", -32601, "Method not found"));
        }
        // Browser admin inputs must pass the envelope and Scope checks in prepare.
        let permission = super::methods::permission(method, kind, client);
        if (client == "dashboard" && method.starts_with("admin.")) || !permission.allowed {
            let mut denied = RpcError::new(
                "SCOPE_DENIED",
                -32001,
                if permission.scope_denial {
                    "Method is not authorized for this scope"
                } else {
                    "Method is not authorized"
                },
            );
            if kind == "system-read" && !permission.scope_denial {
                denied.reason = Some("SYSTEM_READ_ONLY");
            }
            return error(denied);
        }
        let result = dispatcher.dispatch(request, hello, client);
        if dispatcher.should_close() {
            self.closed = true;
        }
        match result {
            Ok(result) => Some(json!({"jsonrpc":"2.0","id":id,"result":result})),
            Err(e) => error(e),
        }
    }
}

fn string_length(value: &Value, min: usize, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| (min..=max).contains(&s.encode_utf16().count()))
}
fn optional(value: &Value, key: &str, check: impl FnOnce(&Value) -> bool) -> bool {
    value.get(key).is_none_or(check)
}
/// Check the RPC envelope, request ID and optional credential shape.
/// Method-specific parameters and permission to pass credentials are checked separately.
pub fn valid_request(value: &Value) -> bool {
    object_keys(
        value,
        &["jsonrpc", "id", "method", "requestId", "params"],
        &["credential"],
    ) && value["jsonrpc"] == "2.0"
        && (value["id"].is_string()
            || value["id"]
                .as_f64()
                .is_some_and(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0))
        && string_length(&value["method"], 1, 128)
        && public_id(&value["requestId"])
        && optional(value, "credential", |v| {
            object_keys(v, &["variableName", "value"], &[])
                && v["variableName"].as_str().is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes().enumerate().all(|(i, b)| {
                            b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                        })
                })
                && string_length(&v["value"], 1, 16384)
                && !v["value"]
                    .as_str()
                    .expect("validated credential")
                    .contains('\0')
        })
}
/// Check the parameters of a `system.hello` request against the Worker contract.
pub fn valid_hello_input(value: &Value) -> bool {
    crate::contract::operation_input("system.hello", value)
}

/// Check a `system.hello` result. [Session::receive] also checks that the
/// connection kind matches the request.
pub fn valid_hello_output(value: &Value) -> bool {
    crate::contract::operation_output("system.hello", value)
}

#[cfg(test)]
mod tests {
    use super::*;
    const GENERATION: &str = "00000000000000000000000000000000";
    const SCOPE_ID: &str = "01900000-0000-4000-8000-000000000001";
    const ID: &str = "01900000-0000-7000-8000-000000000001";

    #[test]
    fn hello_persona_selection_is_optional_strict_and_scoped_only() {
        use crate::access::PersonaSelection;

        let mut input = json!({"protocolVersion":1,"connectionKind":"scoped",
            "client":{"kind":"mcp","adapterId":"codex"},"projectPath":"/fixture"});
        assert!(valid_hello_input(&input));
        for selection in [
            PersonaSelection::Inherit,
            PersonaSelection::Disabled,
            PersonaSelection::Explicit("mira-1".into()),
        ] {
            input["personaSelection"] = json!(selection);
            assert!(valid_hello_input(&input), "{input}");
        }
        for invalid in [
            Value::Null,
            json!({"mode":"unknown"}),
            json!({"mode":"explicit"}),
            json!({"mode":"explicit","personaId":"UPPER"}),
            json!({"mode":"explicit","personaId":"a".repeat(41)}),
            json!({"mode":"disabled","personaId":"mira"}),
        ] {
            input["personaSelection"] = invalid;
            assert!(!valid_hello_input(&input), "{input}");
        }
        for kind in ["global-admin", "system-read"] {
            let mut input =
                json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"}});
            assert!(valid_hello_input(&input));
            input["personaSelection"] = json!({"mode":"explicit","personaId":"mira"});
            assert!(!valid_hello_input(&input), "{input}");
        }
    }

    #[test]
    fn hello_accepts_conversation_identity_and_named_write_scope() {
        let input = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:conversation"},"projectPath":"/fixture","externalSessionId":"conversation-1","memoryAccess":{"readScopes":["work"],"writeScopes":["work"],"writeScope":"work"}});
        assert!(valid_hello_input(&input));
        let output = json!({"protocolVersion":1,"connectionKind":"scoped","connectionId":ID,"generation":GENERATION,"scopeId":SCOPE_ID,"capabilities":{"fts":"ready","vector":"disabled"}});
        assert!(valid_hello_output(&output));
        let mut missing = output.clone();
        missing.as_object_mut().unwrap().remove("generation");
        assert!(!valid_hello_output(&missing));
        let mut malformed = output.clone();
        malformed["generation"] = json!("not-hex");
        assert!(!valid_hello_output(&malformed));
    }

    struct FixtureDispatcher {
        behavior: Value,
        dispatched: Vec<Value>,
        released: Vec<String>,
    }
    impl FixtureDispatcher {
        fn new(behavior: Value) -> Self {
            Self {
                behavior,
                dispatched: vec![],
                released: vec![],
            }
        }
    }
    fn request(method: &str, params: &Value) -> Value {
        json!({"jsonrpc":"2.0","id":1,"requestId":ID,"method":method,"params":params})
    }

    impl Dispatcher for FixtureDispatcher {
        fn supports(&self, method: &str) -> bool {
            method == "fixture.write" || crate::methods::registered(method)
        }
        fn hello(&mut self, input: &Value, _: &str) -> Result<Value, RpcError> {
            match self.behavior["hello"].as_str() {
                Some("safe") => {
                    return Err(RpcError::new("NOT_FOUND", -32004, "Missing test scope"));
                }
                Some("internal") => return Err(RpcError::internal()),
                _ => {}
            }
            let mut value = json!({"protocolVersion":1,"connectionId":ID,"generation":GENERATION,"connectionKind":input["connectionKind"],"capabilities":{"fts":"ready","vector":"disabled"}});
            if self.behavior["hello"] == "wrong-kind" {
                value["connectionKind"] = "global-admin".into();
            }
            if let Some(scope_id) = input.get("scopeId") {
                value["scopeId"] = scope_id.clone();
            }
            if self.behavior["hello"] == "invalid" {
                value["extra"] = 1.into();
            }
            Ok(value)
        }
        fn dispatch(
            &mut self,
            request: &Value,
            hello: &Value,
            client_kind: &str,
        ) -> Result<Value, RpcError> {
            let mut context =
                json!({"hello":hello,"requestId":request["requestId"],"clientKind":client_kind});
            if let Some(credential) = request.get("credential") {
                context["credential"] = credential.clone();
            }
            self.dispatched.push(
                json!({"method":request["method"],"params":request["params"],"context":context}),
            );
            match self.behavior["dispatch"].as_str() {
                Some("safe") => Err(RpcError {
                    code: "DB_BUSY".into(),
                    rpc_code: -32004,
                    message: "Try again".into(),
                    retryable: true,
                    reason: Some("WORKER_TRANSITION_IN_PROGRESS"),
                    values: None,
                }),
                Some("internal") => Err(RpcError::internal()),
                _ => Ok(json!({"accepted":true})),
            }
        }
        fn release(&mut self, id: &str) {
            self.released.push(id.to_owned());
        }
        fn should_close(&self) -> bool {
            self.behavior["close"] == true
        }
    }

    #[test]
    fn admin_denials_distinguish_scope_and_general_errors() {
        for (method, connection, params, message, reason) in [
            (
                "admin.scope.show",
                "system-read",
                json!({"scopeId":"01900000-0000-7000-8000-000000000002"}),
                "Method is not authorized",
                Some("SYSTEM_READ_ONLY"),
            ),
            (
                "admin.backup.create",
                "scoped",
                json!({}),
                "Method is not authorized",
                None,
            ),
            (
                "admin.backup.delete",
                "scoped",
                json!({}),
                "Method is not authorized for this scope",
                None,
            ),
            (
                "admin.work.retry",
                "scoped",
                json!({}),
                "Method is not authorized for this scope",
                None,
            ),
        ] {
            let mut backend = FixtureDispatcher::new(json!({}));
            let mut session = Session {
                hello: Some(
                    json!({"connectionId":ID,"connectionKind":connection,"scopeId":SCOPE_ID}),
                ),
                client_kind: Some("cli".into()),
                ..Default::default()
            };
            let request = request(method, &params);
            let reply = session.receive(&request, &mut backend).unwrap();
            assert_eq!(reply["error"]["data"]["code"], "SCOPE_DENIED", "{method}");
            assert_eq!(reply["error"]["message"], message, "{method}");
            assert_eq!(
                reply["error"]["data"].get("reason"),
                reason.map(Value::from).as_ref(),
                "{method}"
            );
            assert!(backend.dispatched.is_empty(), "{method}");
        }
    }

    const CONNECTION_CLIENTS: [(&str, &[&str]); 3] = [
        ("scoped", &["mcp", "cli", "dashboard", "hook"]),
        ("system-read", &["cli", "dashboard"]),
        ("global-admin", &["cli", "dashboard"]),
    ];
    fn grant_response(
        operation: &str,
        connection: &str,
        client: &str,
    ) -> (Value, FixtureDispatcher) {
        let mut backend = FixtureDispatcher::new(json!({}));
        let mut session = Session::default();
        let hello =
            json!({"protocolVersion":1,"connectionKind":connection,"client":{"kind":client}});
        let opened = session
            .receive(&request("system.hello", &hello), &mut backend)
            .unwrap();
        assert!(opened.get("result").is_some(), "{opened}");
        let response = session
            .receive(&request(operation, &json!({})), &mut backend)
            .unwrap();
        (response, backend)
    }

    #[test]
    fn worker_read_grants_combine_operation_connection_and_client() {
        for operation in [
            "memory.search",
            "memory.find",
            "memory.context",
            "memory.conversations",
            "memory.recent",
            "memory.remembered",
            "memory.related",
            "memory.get",
            "memory.sources",
            "memory.export",
            "profile.list",
            "profile.history",
            "topic.list",
        ] {
            for (connection, clients) in CONNECTION_CLIENTS {
                for client in clients {
                    let (response, _) = grant_response(operation, connection, client);
                    let allowed = match operation {
                        "memory.conversations" => {
                            matches!(connection, "scoped" | "system-read") && *client == "dashboard"
                        }
                        "memory.context" => connection == "scoped" && *client != "hook",
                        "memory.recent" | "memory.remembered" => {
                            connection == "scoped" && matches!(*client, "cli" | "mcp")
                        }
                        _ => matches!(connection, "scoped" | "system-read") && *client != "hook",
                    };
                    assert_eq!(
                        response.get("result").is_some(),
                        allowed,
                        "{operation}/{connection}/{client}: {response}"
                    );
                    if !allowed {
                        assert_eq!(response["error"]["data"]["code"], "SCOPE_DENIED");
                    }
                }
            }
        }
    }

    #[test]
    fn worker_write_grants_and_errors_are_values_before_dispatch() {
        for operation in ["memory.remember", "memory.forget", "session.get"] {
            for (connection, clients) in CONNECTION_CLIENTS {
                for client in clients {
                    let (response, backend) = grant_response(operation, connection, client);
                    // The Hook reads the conversation settings and calls nothing else.
                    let allowed = connection == "scoped"
                        && (matches!(*client, "mcp" | "cli")
                            || (operation == "session.get" && *client == "hook"));
                    assert_eq!(
                        response.get("result").is_some(),
                        allowed,
                        "{operation}/{connection}/{client}: {response}"
                    );
                    if !allowed {
                        assert_eq!(response["error"]["data"]["code"], "SCOPE_DENIED");
                        assert_eq!(response["error"]["message"], "Method is not authorized");
                        assert_eq!(response["error"]["data"]["values"], json!({}));
                        assert!(backend.dispatched.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn dispatched_write_error_keeps_the_worker_message_and_retry_information() {
        let mut backend = FixtureDispatcher::new(json!({"dispatch":"safe"}));
        let mut session = Session::default();
        let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp"}});
        let opened = session
            .receive(&request("system.hello", &hello), &mut backend)
            .unwrap();
        assert!(opened.get("result").is_some());
        let reply = session
            .receive(
                &request("memory.remember", &json!({"body":"test"})),
                &mut backend,
            )
            .unwrap();
        assert_eq!(
            reply["error"],
            json!({
                "code":-32004,"message":"Try again","data":{
                    "requestId":ID,"code":"DB_BUSY","reason":"WORKER_TRANSITION_IN_PROGRESS",
                    "retryable":true,"values":{}
                }
            })
        );
    }

    #[test]
    fn protocol_cases_match() {
        let fixtures: Value = serde_json::from_str(include_str!(
            "../../../test/fixtures/rust-migration/protocol.json"
        ))
        .unwrap();
        for case in fixtures["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut backend = FixtureDispatcher::new(case["behavior"].clone());
            let mut session = Session::default();
            let mut responses = vec![];
            for request in case["requests"].as_array().unwrap() {
                if session.closed {
                    break;
                }
                let value = session.receive(request, &mut backend).unwrap();
                responses.push(json!({"value":value,"closed":session.closed}));
            }
            session.close(&mut backend);
            assert_eq!(
                json!({"responses":responses,"dispatched":backend.dispatched,"released":backend.released}),
                case["expected"],
                "{name}"
            );
        }
    }
}
