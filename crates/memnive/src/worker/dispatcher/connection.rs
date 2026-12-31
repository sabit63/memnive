use super::{CoreDispatcher, DispatchResult, denied, invalid, not_found};
use crate::platform::persona::PersonaSelection;
use crate::scope_host::Metadata;
use memnive_core::{AliasKind, Scope, ScopeId};
use memnive_protocol::access::MemoryAccess;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Connection {
    pub(super) revoked: Option<tokio::sync::watch::Receiver<()>>,
    pub(super) peer: Option<memnive_core::EnvironmentId>,
    pub(super) deletions_at_open: u64,
    pub(super) upload_saved: std::cell::Cell<usize>,
    read: Vec<Scope>,
    write: Vec<Scope>,
    default: Option<ScopeId>,
    all_read: bool,
    pub(super) global_admin: bool,
    pub(super) dashboard_scope: Option<ScopeId>,
    pub(super) external_session: Option<String>,
    pub(super) persona_mcp: bool,
    pub(super) retry_explicit_notes: std::cell::Cell<bool>,
    pub(super) tool_client: bool,
    pub(super) persona_selection: PersonaSelection,
    pub(super) project_path: Option<String>,
    pub(super) capture_scope: Option<Scope>,
    diagnostics: Vec<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PersonaRead {
    None,
    Notes,
    All,
}

impl CoreDispatcher<'_> {
    pub(super) fn origin_id(
        &self,
        connection: &Connection,
    ) -> DispatchResult<memnive_core::EnvironmentId> {
        connection.peer.map_or_else(|| self.environment_id(), Ok)
    }

    #[cfg(test)]
    pub(super) fn connect(
        &self,
        input: &Value,
        host: Option<&Metadata>,
    ) -> DispatchResult<(Connection, Option<ScopeId>)> {
        self.connect_from(input, host, None)
    }

    pub(super) fn connect_from(
        &self,
        input: &Value,
        host: Option<&Metadata>,
        peer: Option<memnive_core::EnvironmentId>,
    ) -> DispatchResult<(Connection, Option<ScopeId>)> {
        let mut connection = Connection {
            peer,
            ..Connection::default()
        };
        match input["connectionKind"]
            .as_str()
            .expect("validated connection kind")
        {
            "global-admin" => connection.global_admin = true,
            "system-read" => connection.all_read = true,
            _ => return self.connect_scoped(input, host, peer),
        }
        Ok((connection, None))
    }

    fn connect_scoped(
        &self,
        input: &Value,
        host: Option<&Metadata>,
        peer: Option<memnive_core::EnvironmentId>,
    ) -> DispatchResult<(Connection, Option<ScopeId>)> {
        let access = MemoryAccess::parse(input["memoryAccess"].clone())
            .map_err(|_| invalid("Invalid memoryAccess grant"))?;
        let mut connection = Connection {
            peer,
            external_session: input["externalSessionId"].as_str().map(str::to_owned),
            persona_mcp: crate::host::Host::persona_mcp(input),
            tool_client: crate::host::Host::is_tool_client(&input["client"]),
            project_path: input["projectPath"].as_str().map(str::to_owned),
            ..Connection::default()
        };
        if let Some(selection) = input.get("personaSelection") {
            if connection.project_path.is_none()
                || !matches!(input["client"]["kind"].as_str(), Some("mcp" | "hook"))
            {
                return Err(invalid(
                    "This connection does not support persona selection",
                ));
            }
            connection.persona_selection = PersonaSelection::deserialize(selection)
                .map_err(|_| invalid("Invalid persona selection"))?;
        }
        let core = match self.core() {
            Ok(core) => core,
            Err(error)
                if input["client"]["kind"] == "dashboard" && input.get("scopeId").is_some() =>
            {
                return Err(error);
            }
            Err(_) => {
                connection
                    .diagnostics
                    .push(json!({"code":"STORAGE_UNAVAILABLE","values":{}}));
                return Ok((connection, None));
            }
        };
        let mut scopes = core.list_scopes(&self.cancel)?;
        scopes.retain(|scope| crate::scope_host::is_work_scope(&scope.name));
        if input["client"]["kind"] == "dashboard"
            && let Some(id) = input["scopeId"].as_str()
        {
            let id: ScopeId = id.parse().expect("validated Scope ID");
            let scope = scopes
                .into_iter()
                .find(|scope| scope.id == id)
                .ok_or_else(not_found)?;
            connection.dashboard_scope = Some(id);
            connection.read.push(scope);
            return Ok((connection, Some(id)));
        }

        let missing = access
            .read_scopes
            .iter()
            .filter(|name| crate::scope_host::is_work_scope(name))
            .filter(|name| !scopes.iter().any(|scope| scope.name == **name));
        connection
            .diagnostics
            .extend(missing.map(|name| json!({"code":"NOT_FOUND","values":{"scope":name}})));
        for scope in &scopes {
            if access.read_scopes.contains(&scope.name) {
                connection.read.push(scope.clone());
            }
        }
        if access.capture_scope.is_some() || !access.write_scopes.is_empty() {
            let config = self.config()?;
            if let Some(scope) = connection
                .read
                .iter()
                .find(|scope| access.capture_scope.as_ref() == Some(&scope.name))
            {
                if config.scope_permission(scope.id).is_log() {
                    connection.capture_scope = Some(scope.clone());
                } else {
                    connection.diagnostics.push(
                        json!({"code":"SCOPE_ROLE_MISMATCH","values":{"captureScope":scope.name}}),
                    );
                }
            }
            for scope in scopes
                .iter()
                .filter(|scope| access.write_scopes.contains(&scope.name))
            {
                if config.scope_permission(scope.id).is_log() {
                    connection.diagnostics.push(json!({
                        "code":"SCOPE_ROLE_MISMATCH","values":{"writeScope":scope.name}
                    }));
                    continue;
                }
                connection.write.push(scope.clone());
                if access.write_scope.as_ref() == Some(&scope.name) {
                    connection.default = Some(scope.id);
                }
            }
        }

        // Path and remote identify a project. Launch-time MemoryAccess grants
        // are the authority for ordinary memory operations.
        let environment_id = self.origin_id(&connection)?;
        let mut matches = scopes.iter().filter(|scope| {
            host.is_some_and(|host| {
                scope.paths.iter().any(|p| {
                    p.environment_id == environment_id && host.path.as_ref() == Some(&p.path)
                }) || scope.aliases.iter().any(|alias| {
                    alias.kind == AliasKind::GitRemote && host.remote.as_ref() == Some(&alias.value)
                })
            })
        });
        let scope_id = matches.next().map(|scope| scope.id);
        if matches.next().is_some() {
            connection
                .diagnostics
                .push(json!({"code":"PROJECT_AMBIGUOUS","values":{}}));
            return Ok((connection, None));
        }
        Ok((connection, scope_id))
    }

    /// Whether the connection's log saves conversations now, not when it connected.
    pub(super) fn captures(&self, connection: &Connection) -> DispatchResult<bool> {
        let Some(log) = &connection.capture_scope else {
            return Ok(false);
        };
        Ok(self.config()?.scope_permission(log.id).captures())
    }

    pub(super) fn current_scopes(&self) -> DispatchResult<Vec<Scope>> {
        Ok(self.core()?.list_scopes(&self.cancel)?)
    }

    pub(super) fn work_scopes(&self) -> DispatchResult<Vec<Scope>> {
        let mut scopes = self.current_scopes()?;
        scopes.retain(|s| crate::scope_host::is_work_scope(&s.name));
        Ok(scopes)
    }

    pub(super) fn check_work_target(&self, target: ScopeId) -> DispatchResult<()> {
        if self
            .current_scopes()?
            .iter()
            .any(|s| s.id == target && !crate::scope_host::is_work_scope(&s.name))
        {
            return Err(invalid("Persona Scopes cannot be used for work"));
        }
        Ok(())
    }

    pub(super) fn read_scopes(
        &self,
        input: &Value,
        connection: &Connection,
        continuation: Option<ScopeId>,
        persona: PersonaRead,
    ) -> DispatchResult<Vec<ScopeId>> {
        let scopes = self.current_scopes()?;
        let requested = input["scopes"]
            .as_array()
            .map(|ids| ids.iter().map(id::<ScopeId>).collect::<BTreeSet<_>>());
        let mut allowed = BTreeSet::new();
        let mut wants_persona = requested.is_none();
        for scope in &scopes {
            if crate::scope_host::is_work_scope(&scope.name) {
                if connection.can_read(scope.id) {
                    allowed.insert(scope.id);
                }
            } else if requested
                .as_ref()
                .is_some_and(|ids| ids.contains(&scope.id))
            {
                wants_persona = true;
            }
        }
        // The reserved name only tells us when to check the live binding.
        // A work-only read never opens the SDK or drains the turn queue.
        if persona != PersonaRead::None
            && wants_persona
            && let Ok(Some(access)) = self.work_persona_read_access(
                connection,
                super::persona::Inspection::Scopes(requested.as_ref()),
            )
        {
            if persona == PersonaRead::Notes {
                allowed.insert(access.notes);
            } else {
                allowed.extend(access.readable.iter().map(|s| s.id));
                // The conversation is readable only when named.
                if requested.is_some() {
                    allowed.extend(access.conversation.iter().map(|s| s.id));
                }
            }
        }
        // A history continuation can still ask core about its deleted Scope.
        if let Some(scope) = continuation
            && !scopes.iter().any(|item| item.id == scope)
        {
            allowed.insert(scope);
        }
        let Some(ids) = requested else {
            return Ok(allowed.into_iter().collect());
        };
        if !ids.is_subset(&allowed) {
            return Err(denied());
        }
        Ok(ids.into_iter().collect())
    }

    pub(super) fn write_scope(
        &self,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult<ScopeId> {
        let scope = input
            .as_str()
            .map_or(connection.default, |_| Some(id(input)))
            .ok_or_else(denied)?;
        if !connection.can_write(scope)
            || !self.current_scopes()?.iter().any(|item| item.id == scope)
        {
            return Err(denied());
        }
        Ok(scope)
    }
}

impl Connection {
    pub(super) fn persona_unavailable(&mut self) {
        self.diagnostics
            .push(json!({"code":"PERSONA_UNAVAILABLE","values":{}}));
    }

    pub(super) fn can_read(&self, scope: ScopeId) -> bool {
        self.all_read || self.global_admin || self.read.iter().any(|allowed| allowed.id == scope)
    }

    pub(super) fn can_write(&self, scope: ScopeId) -> bool {
        self.write.iter().any(|allowed| allowed.id == scope)
    }

    pub(super) fn session(
        &self,
        dispatcher: &CoreDispatcher<'_>,
        access: DispatchResult<Option<super::persona::PersonaScopes>>,
    ) -> DispatchResult {
        // Only the IDs granted at hello survive. A replacement with the same
        // name belongs to a new connection, even if the old grant is cached.
        let scopes = if self.read.is_empty() && self.write.is_empty() {
            Vec::new()
        } else {
            dispatcher.work_scopes()?
        };
        let current = |grant: &Scope| scopes.iter().find(|scope| scope.id == grant.id);
        let mut writes = self.write.iter().filter_map(current).peekable();
        let capture = self.capture_scope.as_ref().and_then(current);
        let mut diagnostics = self.diagnostics.clone();
        let persona = access.unwrap_or_else(|_| {
            if !diagnostics
                .iter()
                .any(|item| item["code"] == "PERSONA_UNAVAILABLE")
            {
                diagnostics.push(json!({"code":"PERSONA_UNAVAILABLE","values":{}}));
            }
            None
        });
        if persona.is_some() {
            diagnostics.retain(|item| item["code"] != "PERSONA_UNAVAILABLE");
        }
        let persona = persona.as_ref();
        let extra = persona.map_or(&[][..], |p| p.readable.as_slice());
        let notes = persona.and_then(|p| extra.iter().find(|s| s.id == p.notes));
        let mut result = json!({
            "readScopes": self.read.iter().filter_map(current).chain(extra).map(scope_summary).collect::<Vec<_>>(),
            "writeScopes": writes.clone().chain(notes).map(scope_summary).collect::<Vec<_>>(),
            "capture": capture.is_some() && dispatcher.captures(self)?,
            "readOnly": writes.peek().is_none() && capture.is_none() && notes.is_none(),
            "diagnostics": diagnostics,
        });
        if let Some(scope) = writes.find(|scope| Some(scope.id) == self.default) {
            result["writeScope"] = scope_summary(scope);
        }
        if let Some(scope) = capture {
            result["captureScope"] = scope_summary(scope);
        }
        if let Some(scope) = persona.and_then(|p| p.conversation.as_ref()) {
            result["personaConversation"] = scope_summary(scope);
        }
        Ok(result)
    }
}

pub(super) fn id<T: std::str::FromStr>(value: &Value) -> T {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .expect("validated identifier")
}

fn scope_summary(scope: &Scope) -> Value {
    json!({"id":scope.id.to_string(),"name":scope.name})
}
