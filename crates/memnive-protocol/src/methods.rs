//! Operation grants, routing and request policies. Dashboard admin grants use the original hello.
//! Their prepared hello carries execution context only, never authorization.
const S: u8 = 1; // scoped
const R: u8 = 2; // system-read
const G: u8 = 4; // global-admin

/// How to identify an uncertain write after a relay connection is lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayWrite {
    /// Never flag an uncertain write.
    Never,
    /// Treat every call as a possible write.
    Always,
    /// Only when `mode` is `execute`.
    Execute,
    /// Only when `mode` is `apply`.
    Apply,
    /// Unless `dryRun` is explicitly true.
    UnlessDryRun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attribute {
    Replay,
    Abandonable,
    Revision,
    RevisionUnlessDryRun,
    PersonaToggle,
    NoDeadline,
    Transfer,
    MemoryRead,
    MemoryCommandOrSession,
    Maintenance,
    ScopeChange,
    WakeLanes,
    TimeZone,
    Diagnostic,
}

/// Access to local persona operations when the Worker is a relay terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonaAccess {
    LocalOnly,
    Inventory,
    DirectorySelection,
    Context,
}

struct Policy {
    persona: Option<PersonaAccess>,
    route: Route,
    relay_write: RelayWrite,
    attributes: &'static [Attribute],
}

// Sorted by name. Grants are CLI, MCP, Dashboard, Hook, followed by the
// connections using the scope-denial error text for non-Hook clients.
// Replay is opt-in. A Dashboard revision check is independent of relay writes.
macro_rules! operations {
    ($(($name:literal, $clients:expr, $errors:expr, $route:ident, $write:ident $(, $attr:ident)* $(; $persona:ident)?)),* $(,)?) => {
        /// Sorted method names, client grants (CLI, MCP, Dashboard, Hook) and the
        /// scope-denial mask. Bits 1, 2 and 4 represent scoped, system-read and
        /// global-admin connections. Prefer [permission] for a single lookup.
        pub const PERMISSIONS: &[(&str, [u8; 4], u8)] = &[$(($name, $clients, $errors)),*];
        const POLICIES: &[Policy] = &[$(Policy {
            persona: operations!(@persona $($persona)?),
            route: Route::$route,
            relay_write: RelayWrite::$write,
            attributes: &[$(Attribute::$attr),*],
        }),*];
    };
    (@persona) => { None };
    (@persona $access:ident) => { Some(PersonaAccess::$access) };
}

operations! {
    ("admin.backup.create", [G, 0, G, 0], G, Upstream, Always, Revision, NoDeadline),
    ("admin.backup.delete", [G, 0, G, 0], G | S, Upstream, Always, Revision),
    ("admin.backup.list", [G, 0, S | R, 0], G | S, Upstream, Never, Replay),
    ("admin.backup.restore", [G, 0, G, 0], G, Upstream, UnlessDryRun, Revision, NoDeadline),
    ("admin.backup.show", [G, 0, S | R, 0], G | S, Upstream, Never, Replay),
    ("admin.config.get", [G | S, 0, S | R, 0], G | S, Upstream, Never, Replay),
    ("admin.config.init", [G, 0, 0, 0], G | S, Upstream, UnlessDryRun),
    ("admin.config.list", [G | S, 0, S | R, 0], G | S, Upstream, Never, Replay),
    ("admin.config.reset", [G, 0, 0, 0], G | S, Upstream, UnlessDryRun),
    ("admin.data.export", [G, 0, S, 0], G | S, Both, Never, Revision, NoDeadline, Transfer),
    ("admin.data.import", [G, 0, 0, 0], G | S, Both, Never, NoDeadline, Transfer),
    ("admin.data.purge", [G, 0, S, 0], G | S, Upstream, UnlessDryRun, Revision, NoDeadline),
    ("admin.database.status", [G, 0, S | R, 0], G | S, Upstream, Never, Replay),
    ("admin.history.import", [G, 0, G, 0], G, Both, Always, Revision, NoDeadline, Transfer, Abandonable),
    ("admin.history.scan", [G, 0, G, 0], G, Both, Never, Replay, NoDeadline, Transfer),
    ("admin.integration.add", [G, 0, 0, 0], G | S, Local, Never),
    ("admin.integration.list", [G, 0, 0, 0], G | S, Local, Never),
    ("admin.integration.remove", [G, 0, 0, 0], G | S, Local, Never),
    ("admin.integration.test", [G, 0, 0, 0], G | S, Local, Never),
    ("admin.integration.update", [G, 0, 0, 0], G | S, Local, Never),
    ("admin.knowledge.delete", [G, 0, S, 0], G | S | R, Upstream, Always, Revision, NoDeadline),
    ("admin.knowledge.outdated", [G, 0, S | R, 0], G | S | R, Upstream, Never, Replay, NoDeadline),
    ("admin.knowledge.rebuild", [G, 0, S, 0], G | S | R, Upstream, Execute, Revision, NoDeadline),
    ("admin.knowledge.rejudge", [G, 0, S, 0], G | S | R, Upstream, Execute, Revision, NoDeadline),
    ("admin.knowledge.sessions", [G, 0, S | R, 0], G | S | R, Upstream, Never, Replay, NoDeadline),
    ("admin.persona.belief.delete", [G, 0, G, 0], G | S, Local, Never, RevisionUnlessDryRun, NoDeadline; LocalOnly),
    ("admin.persona.conversations", [G, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.create", [G, 0, 0, 0], G | S, Local, Never; LocalOnly),
    ("admin.persona.delete", [G, 0, G, 0], G | S, Local, Never, RevisionUnlessDryRun, NoDeadline; LocalOnly),
    ("admin.persona.direction.show", [G, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.direction.update", [G, 0, G, 0], G | S, Local, Always, Revision; LocalOnly),
    ("admin.persona.discard", [G, 0, 0, 0], G | S, Local, Never, NoDeadline; LocalOnly),
    ("admin.persona.embedding", [G, 0, G, 0], G | S, Local, Always, RevisionUnlessDryRun, PersonaToggle; LocalOnly),
    ("admin.persona.evidence", [0, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.export", [G, 0, 0, 0], G | S, Local, Never; LocalOnly),
    ("admin.persona.fork", [G, 0, 0, 0], G | S, Local, Never, NoDeadline; LocalOnly),
    ("admin.persona.history", [0, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.icon.update", [G, 0, G, 0], G | S, Local, UnlessDryRun, RevisionUnlessDryRun; LocalOnly),
    ("admin.persona.inspect", [G, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.inventory", [G, 0, R, 0], G | S, Both, Never, Replay; Inventory),
    ("admin.persona.learning", [G, 0, G, 0], G | S, Local, Always, RevisionUnlessDryRun, PersonaToggle; LocalOnly),
    ("admin.persona.memories", [G, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.memory", [0, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.recover", [G, 0, 0, 0], G | S, Local, Never; LocalOnly),
    ("admin.persona.seed", [0, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.select", [G, 0, G, 0], G | S, Local, Always, Revision; DirectorySelection),
    ("admin.persona.state", [G, 0, G, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.usage.intervals", [G, 0, R, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.usage.show", [G, 0, R, 0], G | S, Local, Never, Replay; LocalOnly),
    ("admin.persona.work-boundary", [G, 0, G, 0], G | S, Local, Always, RevisionUnlessDryRun, PersonaToggle; LocalOnly),
    ("admin.provider.add", [G, 0, G, 0], G, Both, Always, Revision, WakeLanes),
    ("admin.provider.credential.check", [G, 0, G, 0], G, Upstream, Never, Replay),
    ("admin.provider.credentials", [G, 0, G, 0], G, Upstream, Never, Replay),
    ("admin.provider.list", [G | S, 0, S | R, 0], G | S, Upstream, Never, Replay),
    ("admin.provider.remove", [G, 0, G, 0], G | S, Upstream, Always, Revision, WakeLanes),
    ("admin.provider.select", [G, 0, G, 0], G, Upstream, Apply, Revision),
    ("admin.provider.test", [G, 0, G, 0], G, Both, Never, Revision, NoDeadline, Abandonable),
    ("admin.provider.update", [G, 0, G, 0], G, Both, Always, Revision),
    ("admin.remote.code", [G, 0, G, 0], G, Local, Always, Revision),
    ("admin.remote.devices", [G, 0, G, 0], G, Local, Never, Replay),
    ("admin.remote.revoke", [G, 0, G, 0], G, Local, Always, Revision),
    ("admin.scope.create", [G, 0, G, 0], G, Both, Always, Revision, ScopeChange, WakeLanes),
    ("admin.scope.delete", [G, 0, G, 0], G, Both, Always, Revision, NoDeadline, ScopeChange, WakeLanes),
    ("admin.scope.delete.preview", [G, 0, G, 0], G, Both, Never, Replay, NoDeadline, Transfer),
    ("admin.scope.list", [G | S | R, 0, S | R | G, 0], G | S | R, Upstream, Never, Replay),
    ("admin.scope.show", [G | S, 0, S, 0], G | S, Upstream, Never, Replay),
    ("admin.scope.update", [G, 0, G, 0], G, Both, Always, Revision, ScopeChange, WakeLanes),
    ("admin.search.cache.clear", [G, 0, 0, 0], G | S, Upstream, Always),
    ("admin.usage.intervals", [0, 0, S | R, 0], G | S | R, Upstream, Never, Replay),
    ("admin.usage.show", [G, 0, S | R, 0], G | S | R, Upstream, Never, Replay),
    ("admin.work.retry", [G, 0, 0, 0], G | S, Upstream, Always, WakeLanes),
    ("admin.worker.logs", [G, 0, S | R, 0], G | S, Both, Never, Replay),
    ("admin.worker.start", [G, 0, 0, 0], G | S, Local, Never),
    ("admin.worker.status", [G, 0, S | R, 0], G | S, Local, Never, Replay),
    ("admin.worker.stop", [G, 0, 0, 0], G | S, Local, Never),
    ("dashboard.admin.execute.v1", [0, 0, S | R | G, 0], 0, Envelope, Never),
    ("memory.capture", [0, S, 0, 0], 0, Upstream, Always, MemoryCommandOrSession, TimeZone),
    ("memory.context", [S, S, S, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("memory.conversations", [0, 0, S | R, 0], 0, Upstream, Never, Replay),
    ("memory.export", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("memory.find", [S | R, S, S | R, 0], 0, Both, Never, Replay, MemoryRead),
    ("memory.forget", [S, S, 0, 0], 0, Upstream, Execute, MemoryCommandOrSession),
    ("memory.get", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("memory.recent", [S, S, 0, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("memory.related", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("memory.remember", [S, S, 0, 0], 0, Both, Always, MemoryCommandOrSession, WakeLanes, TimeZone),
    ("memory.remembered", [S, S, 0, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("memory.search", [S | R, S, S | R, 0], 0, Both, Never, Replay, MemoryRead),
    ("memory.sources", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("persona.context", [0, 0, 0, S], 0, Local, Never; Context),
    ("persona.direction.show", [0, S, 0, 0], 0, Upstream, Never, Replay),
    ("persona.direction.update", [0, S, 0, 0], 0, Upstream, Always),
    ("persona.http-context", [0, S, 0, 0], 0, Upstream, Always),
    ("persona.http-turn", [0, S, 0, 0], 0, Upstream, Always, MemoryCommandOrSession, WakeLanes, TimeZone),
    ("profile.history", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("profile.list", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("session.get", [S, S, 0, S], 0, Upstream, Never, Replay, MemoryCommandOrSession),
    ("system.diagnose", [S | R, S | R, S | R, 0], 0, Both, Never, Replay, Diagnostic),
    ("system.status", [S | R, S | R, S | R, 0], 0, Both, Never, Replay, Diagnostic),
    ("system.work", [S | R, S | R, S | R, 0], 0, Upstream, Never, Replay),
    ("topic.list", [S | R, S, S | R, 0], 0, Upstream, Never, Replay, MemoryRead),
    ("topic.rebuild", [S, S, 0, 0], 0, Upstream, Always, Maintenance, WakeLanes),
}

/// Where the Worker can handle an operation when using a relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Handled locally.
    Local,
    /// Routed to the upstream Worker in remote mode.
    Upstream,
    /// Supports local processing as well as upstream handling.
    Both,
    /// Dashboard wrapper whose inner operation has its own policy.
    Envelope,
}

fn index(method: &str) -> Option<usize> {
    PERMISSIONS
        .binary_search_by_key(&method, |&(operation, ..)| operation)
        .ok()
}

/// Whether the operation can be sent to an upstream Worker.
pub fn relay_enabled(method: &str) -> bool {
    matches!(route(method), Some(Route::Upstream | Route::Both))
}

/// Look up the routing policy, returning `None` for unknown methods.
pub fn route(method: &str) -> Option<Route> {
    Some(POLICIES[index(method)?].route)
}

/// Returns the local persona access policy, if this operation requires one.
pub fn persona_access(method: &str) -> Option<PersonaAccess> {
    POLICIES[index(method)?].persona
}

fn has(method: &str, attribute: Attribute) -> bool {
    index(method).is_some_and(|i| POLICIES[i].attributes.contains(&attribute))
}

/// Classify possible writes on relay disconnect. Unknown methods return [RelayWrite::Never].
pub fn relay_write(method: &str) -> RelayWrite {
    index(method).map_or(RelayWrite::Never, |i| POLICIES[i].relay_write)
}

/// A disconnected client may repeat the request without knowing its outcome.
pub fn can_replay(method: &str) -> bool {
    has(method, Attribute::Replay)
}

/// Whether a client may stop waiting for an already dispatched operation.
pub fn abandonable(method: &str, input: &serde_json::Value) -> bool {
    can_replay(method)
        || has(method, Attribute::Abandonable)
        || input["dryRun"] == true
        || input["mode"] == "preview"
}

/// Dashboard mutations can require a config revision on apply while allowing previews without one.
pub fn dashboard_revision_required(method: &str, input: &serde_json::Value) -> bool {
    has(method, Attribute::Revision)
        || (has(method, Attribute::RevisionUnlessDryRun) && input["dryRun"] != true)
}

/// Whether the method previews or changes a per-persona toggle.
pub fn persona_toggle(method: &str) -> bool {
    has(method, Attribute::PersonaToggle)
}

/// Operations whose duration grows with the data or with a configured timeout.
pub fn waits_without_deadline(method: &str) -> bool {
    has(method, Attribute::NoDeadline)
}

/// Whether the operation uses the data transfer policy.
pub fn transfer(method: &str) -> bool {
    has(method, Attribute::Transfer)
}

/// These inputs share timestamp checks and the same RPC error envelope.
pub fn uses_memory_command_or_session_validation(method: &str) -> bool {
    has(method, Attribute::MemoryCommandOrSession)
}

/// Whether to apply the shared memory read checks.
pub fn uses_memory_read_validation(method: &str) -> bool {
    has(method, Attribute::MemoryRead)
}

/// Whether the operation belongs to Worker maintenance.
pub fn maintenance(method: &str) -> bool {
    has(method, Attribute::Maintenance)
}

/// Whether the operation can change Scope definitions.
pub fn changes_scope(method: &str) -> bool {
    has(method, Attribute::ScopeChange)
}

/// Whether the operation is marked to wake background processing lanes.
pub fn always_wakes_lanes(method: &str) -> bool {
    has(method, Attribute::WakeLanes)
}

/// Whether the relay must include the caller's time zone.
pub fn relay_requires_time_zone(method: &str) -> bool {
    has(method, Attribute::TimeZone)
}

/// Whether the method reports Worker status or diagnostics.
pub fn diagnostic(method: &str) -> bool {
    has(method, Attribute::Diagnostic)
}

fn grants(method: &str) -> Option<([u8; 4], u8)> {
    let (_, clients, scope_errors) = PERMISSIONS[index(method)?];
    Some((clients, scope_errors))
}

pub(crate) fn registered(method: &str) -> bool {
    grants(method).is_some()
}

/// Method-level grant before checking individual resources or Dashboard envelopes.
#[derive(Default)]
pub struct Permission {
    /// Whether this client and connection kind may invoke the method.
    pub allowed: bool,
    /// Whether a denial should use the Scope-specific message.
    pub scope_denial: bool,
}

/// Look up the method grant. Unknown methods, connections and clients are denied.
pub fn permission(method: &str, connection: &str, client: &str) -> Permission {
    let connection = match connection {
        "scoped" => S,
        "system-read" => R,
        "global-admin" => G,
        _ => return Permission::default(),
    };
    let client = match client {
        "cli" => 0,
        "mcp" => 1,
        "dashboard" => 2,
        "hook" => 3,
        _ => return Permission::default(),
    };
    let Some((grants, scope_errors)) = grants(method) else {
        return Permission::default();
    };
    Permission {
        allowed: grants[client] & connection != 0,
        scope_denial: client != 3 && scope_errors & connection != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_persona_operations_have_explicit_access() {
        use super::{PersonaAccess::*, persona_access};
        for &(method, ..) in super::PERMISSIONS {
            let expected = match method {
                "admin.persona.inventory" => Some(Inventory),
                "admin.persona.select" => Some(DirectorySelection),
                "persona.context" => Some(Context),
                _ if method.starts_with("admin.persona.") => Some(LocalOnly),
                _ => None,
            };
            assert_eq!(persona_access(method), expected, "{method}");
        }
    }

    #[test]
    fn persona_fork_requires_local_cli_global_admin() {
        let method = "admin.persona.fork";
        assert!(waits_without_deadline(method));
        assert_eq!(route(method), Some(Route::Local));
        assert!(!relay_enabled(method));
        assert_eq!(relay_write(method), RelayWrite::Never);
        for client in ["cli", "mcp", "dashboard", "hook"] {
            for grant in ["global-admin", "system-read", "scoped"] {
                assert_eq!(
                    permission(method, grant, client).allowed,
                    client == "cli" && grant == "global-admin"
                );
            }
        }
    }

    #[test]
    fn operation_policies_match_grants_and_routes() {
        for &(method, grants, _) in PERMISSIONS {
            let dashboard = grants[2] != 0;
            let revision = dashboard_revision_required(method, &json!({}));
            let envelope = route(method) == Some(Route::Envelope);
            assert_eq!(envelope, method == "dashboard.admin.execute.v1", "{method}");
            assert!(grants.iter().any(|mask| *mask != 0), "{method}");
            if dashboard && !envelope {
                assert_ne!(can_replay(method), revision, "{method}");
            }
            if revision {
                assert!(dashboard && method.starts_with("admin."), "{method}");
            }
            if can_replay(method) {
                assert_eq!(relay_write(method), RelayWrite::Never, "{method}");
            }
            if transfer(method) {
                assert_eq!(route(method), Some(Route::Both), "{method}");
                assert!(waits_without_deadline(method), "{method}");
            }
            if relay_requires_time_zone(method) {
                assert!(relay_enabled(method), "{method}");
                assert!(
                    uses_memory_command_or_session_validation(method),
                    "{method}"
                );
            }
            let validators = [
                uses_memory_read_validation(method),
                uses_memory_command_or_session_validation(method),
                maintenance(method),
            ];
            assert!(
                validators.into_iter().filter(|enabled| *enabled).count() <= 1,
                "{method}"
            );
        }
        assert!(!can_replay("unknown"));
        assert!(!can_replay("dashboard.admin.execute.v1"));
    }

    #[test]
    fn abandonment_includes_previews_and_selected_non_replayable_operations() {
        for &(method, _, _) in PERMISSIONS {
            assert_eq!(
                abandonable(method, &json!({})),
                can_replay(method)
                    || matches!(method, "admin.history.import" | "admin.provider.test"),
                "{method}"
            );
        }
        assert!(abandonable("admin.data.purge", &json!({"dryRun":true})));
        assert!(!abandonable("admin.data.purge", &json!({"dryRun":false})));
        assert!(abandonable(
            "admin.knowledge.rebuild",
            &json!({"mode":"preview"})
        ));
        assert!(!abandonable(
            "admin.knowledge.rebuild",
            &json!({"mode":"execute"})
        ));
        assert!(!abandonable(
            "admin.provider.select",
            &json!({"mode":"apply"})
        ));
    }

    #[test]
    fn validation_replay_and_revision_are_independent() {
        assert!(uses_memory_command_or_session_validation("session.get"));
        assert!(can_replay("session.get"));
        assert!(!can_replay("memory.remember"));
        assert!(!can_replay("persona.http-context"));
        let preview = json!({"dryRun":true});
        for method in [
            "admin.persona.belief.delete",
            "admin.persona.delete",
            "admin.persona.embedding",
            "admin.persona.work-boundary",
            "admin.persona.learning",
        ] {
            assert!(dashboard_revision_required(
                method,
                &serde_json::Value::Null
            ));
            assert!(!can_replay(method));
            assert!(!dashboard_revision_required(method, &preview));
            assert!(dashboard_revision_required(
                method,
                &json!({"dryRun":false})
            ));
        }
        for method in ["admin.provider.test", "admin.data.export"] {
            assert!(!can_replay(method));
            assert!(dashboard_revision_required(method, &preview));
            assert_eq!(relay_write(method), RelayWrite::Never);
        }
        assert!(dashboard_revision_required(
            "admin.backup.restore",
            &preview
        ));
    }

    #[test]
    fn every_permission_has_a_route() {
        for &(method, ..) in PERMISSIONS {
            assert!(super::route(method).is_some(), "missing route for {method}");
        }
    }

    #[test]
    fn permission_rows_are_unique_and_sorted_by_method() {
        assert!(PERMISSIONS.windows(2).all(|rows| rows[0].0 < rows[1].0));
    }

    #[test]
    fn persona_deletions_require_local_cli_or_dashboard_global_admin() {
        for method in ["admin.persona.delete", "admin.persona.belief.delete"] {
            assert_eq!(route(method), Some(Route::Local));
            assert_eq!(relay_write(method), RelayWrite::Never);
            assert!(waits_without_deadline(method));
            assert!(!persona_toggle(method));
            for kind in ["global-admin", "scoped", "system-read"] {
                for client in ["cli", "dashboard"] {
                    assert_eq!(
                        permission(method, kind, client).allowed,
                        kind == "global-admin"
                    );
                }
                for client in ["mcp", "hook"] {
                    assert!(!permission(method, kind, client).allowed);
                }
            }
        }
    }

    #[test]
    fn persona_usage_is_local_and_has_the_inventory_grants() {
        for operation in ["admin.persona.usage.intervals", "admin.persona.usage.show"] {
            assert_eq!(super::route(operation), Some(super::Route::Local));
            assert_eq!(
                super::grants(operation),
                super::grants("admin.persona.inventory")
            );
            assert!(permission(operation, "global-admin", "cli").allowed);
            assert!(permission(operation, "system-read", "dashboard").allowed);
            assert!(!permission(operation, "scoped", "dashboard").allowed);
        }
    }

    #[test]
    fn dashboard_manages_the_backups_it_lists() {
        for operation in [
            "admin.backup.create",
            "admin.backup.delete",
            "admin.backup.restore",
        ] {
            assert!(
                permission(operation, "global-admin", "dashboard").allowed,
                "{operation}"
            );
            assert!(
                !permission(operation, "scoped", "dashboard").allowed,
                "{operation}"
            );
        }
    }

    #[test]
    fn scoped_cli_admin_permissions_are_read_only() {
        for operation in [
            "admin.integration.add",
            "admin.integration.list",
            "admin.integration.remove",
            "admin.integration.test",
            "admin.integration.update",
            "admin.config.init",
            "admin.config.reset",
            "admin.provider.remove",
        ] {
            assert!(
                !permission(operation, "scoped", "cli").allowed,
                "{operation} should be denied for scoped CLI"
            );
            assert!(
                permission(operation, "global-admin", "cli").allowed,
                "{operation} should be allowed for global-admin CLI"
            );
        }

        for operation in [
            "admin.config.get",
            "admin.config.list",
            "admin.provider.list",
            "admin.scope.show",
        ] {
            assert!(
                permission(operation, "scoped", "cli").allowed,
                "{operation} should remain allowed for scoped CLI"
            );
        }
    }
}
