use super::{cli_setup, cli_worker};
use memnive::{
    ipc::{WorkerEndpoint, WorkerIpcClient},
    platform::{PlatformPaths, WorkerLease},
    provider_credentials,
};
use memnive_core::ApiKey;
use memnive_protocol::{contract, methods::waits_without_deadline};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::{
    cell::Cell,
    future::Future,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

mod display;
mod reply;
pub(super) use reply::interpret_reply;
#[cfg(test)]
use reply::safe_rpc_message;
use reply::{AdminReply, checked_reply};
pub(super) mod invocation;

pub(super) struct Invocation {
    command: String,
    method: String,
    input: Value,
    json: bool,
    home: PathBuf,
    explicit_home: bool,
    confirmation: Option<Confirmation>,
    unresolved_scope: Option<&'static str>,
    follow_logs: bool,
    prepare_selection: bool,
    dry_run: bool,
    restart_worker: bool,
}

impl Invocation {
    fn invalid_arguments(&self, request: &str) -> u8 {
        argument_failure(
            &self.command,
            request,
            &cli_setup::Error::usage("Invalid command arguments."),
            self.json,
        )
    }
}

fn confirmation_failure(invocation: &Invocation, request: &str, message: &str) -> u8 {
    failure(
        &invocation.command,
        request,
        "FAILED_PRECONDITION",
        "CONFIRMATION_REQUIRED",
        message,
        invocation.json,
    );
    2
}

fn stop_timeout(input: &Value) -> Duration {
    let millis = contract::optional_integer(&input["timeoutMilliseconds"])
        .expect("validated stop timeout")
        .unwrap_or(30_000);
    Duration::from_millis(millis)
}

fn request_timeout(method: &str, input: &Value) -> Option<Duration> {
    if waits_without_deadline(method) {
        None
    } else if method == "admin.worker.stop" {
        Some(stop_timeout(input) + Duration::from_secs(5))
    } else {
        Some(Duration::from_secs(30))
    }
}

const CONFIRMATION_REQUIRED: &str = "Confirmation required. Run it in a terminal or pass --yes.";

#[derive(Clone, Copy)]
enum ExactAction {
    DeleteScope,
    PurgeData,
    DeleteKnowledge,
    RestoreBackup,
    DiscardPersonas,
}

impl ExactAction {
    /// The Worker input field that carries the confirmation, if the
    /// operation takes one.
    fn field(self) -> Option<&'static str> {
        match self {
            Self::DeleteScope => Some("confirmedName"),
            Self::PurgeData => Some("confirmedScopeId"),
            Self::DeleteKnowledge => None,
            Self::RestoreBackup | Self::DiscardPersonas => Some("confirmedBackupId"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::DeleteScope | Self::PurgeData | Self::DeleteKnowledge => "Scope name",
            Self::RestoreBackup | Self::DiscardPersonas => "Backup ID",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::DeleteScope => {
                "delete this Scope and its memories (conversations saved in persona memory are kept)"
            }
            Self::PurgeData => {
                "purge this Scope's data (conversations saved in persona memory are kept)"
            }
            Self::DeleteKnowledge => "delete this Scope's knowledge and turn generation off",
            Self::DiscardPersonas => {
                "discard all personas and restore this backup (forgotten memories may return and personas will stay archived even if restore fails)"
            }
            Self::RestoreBackup => "restore this backup (this may bring back forgotten memories)",
        }
    }
}

enum Confirmation {
    Ordinary {
        prompt: String,
        yes: bool,
    },
    Exact {
        action: ExactAction,
        expected: Option<String>,
        provided: Option<String>,
    },
}
impl Confirmation {
    fn set_scope_name(&mut self, scope: &Value, input: &mut Value) {
        input["confirmedName"] = scope["name"].clone();
        if let Self::Exact { expected, .. } = self {
            *expected = Some(
                scope["name"]
                    .as_str()
                    .expect("validated Scope name")
                    .to_owned(),
            );
        }
    }
    fn accepts(&self, answer: Option<&str>, interactive: bool) -> bool {
        match self {
            Self::Ordinary { yes, .. } => *yes || interactive && answer.is_some_and(affirmative),
            Self::Exact {
                expected, provided, ..
            } => expected.as_deref().is_some_and(|value| {
                provided
                    .as_deref()
                    .map_or(interactive && answer == Some(value), |arg| arg == value)
            }),
        }
    }
    fn check(&self, answer: Option<&str>, interactive: bool) -> Result<bool, String> {
        if self.accepts(answer, interactive) {
            Ok(true)
        } else if let Self::Exact {
            action,
            provided: Some(_),
            ..
        } = self
        {
            Err(format!(
                "The --confirm value does not match the {}.",
                action.label()
            ))
        } else if interactive && self.can_prompt() && answer.is_some() {
            Ok(false)
        } else if interactive {
            Err("Cancelled.".into())
        } else {
            match self {
                Self::Ordinary { .. } => Err(CONFIRMATION_REQUIRED.into()),
                Self::Exact { action, .. } => Err(format!(
                    "Confirmation required. Run it in a terminal or pass --confirm <{}>.",
                    action.label()
                )),
            }
        }
    }
    fn can_prompt(&self) -> bool {
        match self {
            Self::Ordinary { yes, .. } => !yes,
            Self::Exact { provided, .. } => provided.is_none(),
        }
    }
    fn prompt(&self) -> String {
        match self {
            Self::Ordinary { prompt, .. } => prompt.clone(),
            Self::Exact {
                action, expected, ..
            } => {
                format!(
                    "Type {} to {}",
                    expected.as_deref().expect("prepared confirmation"),
                    action.description()
                )
            }
        }
    }
}

pub(super) async fn run(prepared: invocation::Prepared) -> u8 {
    let mut request = Uuid::now_v7().to_string();
    let mut invocation = match prepared {
        Ok(invocation) => invocation,
        Err(error) => {
            return argument_failure(
                &error.command,
                &request,
                &cli_setup::Error::usage(error.message),
                error.json,
            );
        }
    };
    let command = invocation.command.clone();
    let json = invocation.json;
    if invocation.prepare_selection {
        let result = crate::cli_provider::select_provider(
            &invocation.input,
            invocation.dry_run,
            async |method, input| cli_setup::request(&invocation.home, method, input, None).await,
            |preview| {
                if !json {
                    output(
                        &format!("{command} preview"),
                        &request,
                        preview,
                        &[],
                        false,
                        "ok",
                    );
                }
                confirm_invocation(&invocation)
            },
        )
        .await;
        return match result {
            Ok(Some(data)) => {
                if !json && data["status"] == "already_selected" {
                    println!("Provider is already selected.");
                }
                output(&command, &request, &data, &[], json, "ok");
                0
            }
            Ok(None) => cancelled_confirmation(),
            Err(error) => setup_failure(&invocation, &request, &error),
        };
    }
    let preview = match scoped_preview(&mut invocation, &request).await {
        Ok(preview) => preview,
        Err(status) => return status,
    };
    if let Some(preview) = preview {
        if invocation.dry_run {
            output(&command, &request, &preview, &[], json, "ok");
            return 0;
        }
        if !json {
            output(
                &format!("{command} preview"),
                &request,
                &preview,
                &[],
                false,
                "ok",
            );
        }
    }

    if matches!(
        invocation.method.as_str(),
        "admin.backup.restore" | "admin.persona.discard"
    ) && invocation.dry_run
    {
        strip_restore_confirmation(&mut invocation.input);
    }
    if preview_before_confirmation(&invocation) && !invocation.dry_run {
        let mut planned = invocation.input.clone();
        if matches!(
            invocation.method.as_str(),
            "admin.backup.restore" | "admin.persona.discard"
        ) {
            strip_restore_confirmation(&mut planned);
        } else {
            complete_exact_confirmation(&invocation.confirmation, &mut planned);
        }
        planned["dryRun"] = json!(true);
        let preview_command = format!("{command} preview");
        let (data, issues) = match admin_preview(
            &invocation,
            &invocation.method,
            planned,
            &request,
            &preview_command,
        )
        .await
        {
            Ok(preview) => preview,
            Err(status) => return status,
        };
        if !json {
            output(&preview_command, &request, &data, &issues, false, "ok");
        }
        if invocation.method == "admin.persona.discard" {
            bind_persona_discard(&mut invocation.input, &data);
        } else if invocation.method == "admin.backup.restore" {
            bind_bundle_restore(&mut invocation.input, &data);
        }
        if invocation.method == "admin.data.purge"
            && let Some(id) = invocation.input.get("confirmedScopeId")
            && *id != invocation.input["scopeId"]
        {
            return confirmation_failure(
                &invocation,
                &request,
                "confirmedScopeId does not match scopeId.",
            );
        }
    }
    if let Some(Confirmation::Exact {
        action: ExactAction::PurgeData | ExactAction::DeleteKnowledge,
        expected: None,
        ..
    }) = &invocation.confirmation
    {
        let input = json!({"scopeId": invocation.input["scopeId"]});
        let scope =
            match admin_preview(&invocation, "admin.scope.show", input, &request, &command).await {
                Ok((scope, _)) => scope,
                Err(status) => return status,
            };
        if let Some(confirmation) = &mut invocation.confirmation {
            confirmation.set_scope_name(&scope, &mut invocation.input);
        }
    }
    match confirm_invocation(&invocation) {
        Ok(true) => (),
        Ok(false) => return cancelled_confirmation(),
        Err(error) => return setup_failure(&invocation, &request, &error),
    }
    complete_exact_confirmation(&invocation.confirmation, &mut invocation.input);
    if matches!(
        invocation.method.as_str(),
        "system.status" | "system.diagnose"
    ) {
        return run_system(&mut invocation, &request).await;
    }
    if let Err(status) = resolve_scope(&mut invocation, &request).await {
        return status;
    }
    if !contract::operation_input(&invocation.method, &invocation.input) {
        return invocation.invalid_arguments(&request);
    }
    let integration = matches!(
        invocation.method.as_str(),
        "admin.integration.update" | "admin.integration.remove"
    );
    if integration
        && let Ok(records) = memnive::host_setup::integrations(&invocation.home)
        && let Some(record) = records
            .iter()
            .find(|record| record["integrationId"] == invocation.input["integrationId"])
    {
        let environment = match memnive::process_environment::read() {
            Ok(environment) => environment,
            Err(error) => return setup_failure(&invocation, &request, &error.into()),
        };
        if let Err(error) =
            cli_setup::check_integration_recorded_paths(&invocation.home, record, &environment)
        {
            if !invocation.dry_run
                && let Ok(Some(mut client)) = cli_setup::existing_admin(&invocation.home).await
                && let Ok(paths) = PlatformPaths::for_home(&invocation.home)
                && let Err(mismatch) = cli_setup::check_integration_home(&mut client, &paths).await
            {
                return setup_failure(&invocation, &request, &mismatch);
            }
            return setup_failure(&invocation, &request, &error);
        }
    }
    let mut integration_client = None;
    if integration && !invocation.dry_run {
        let mut client = match cli_worker::connect_admin(&invocation.home).await {
            Ok(client) => client,
            Err(error) => return worker_failure(&invocation, &request, &error),
        };
        let paths = match PlatformPaths::for_home(&invocation.home) {
            Ok(paths) => paths,
            Err(error) => return setup_failure(&invocation, &request, &error.into()),
        };
        if let Err(error) = cli_setup::check_integration_home(&mut client, &paths).await {
            return setup_failure(&invocation, &request, &error);
        }
        integration_client = Some(client);
    }
    let mut result = async |request: &mut String| {
        if invocation.follow_logs {
            return follow_worker_logs(&invocation, request).await;
        }
        let mut client = if let Some(client) = integration_client.take() {
            client
        } else if invocation.method.starts_with("system.") {
            super::cli_worker::connect_system(&invocation.home).await?
        } else if matches!(
            invocation.method.as_str(),
            "admin.worker.stop" | "admin.worker.status"
        ) {
            // Neither inspecting nor stopping a Worker should start it.
            let paths = PlatformPaths::for_home(&invocation.home)?;
            let endpoint = WorkerEndpoint::for_paths(&paths);
            match worker_owner(&paths, &endpoint).await? {
                WorkerOwner::Running(client) => client,
                WorkerOwner::Vacant(lease) => {
                    if let Some(mut lease) = lease {
                        lease.release()?;
                    }
                    return Ok(
                        json!({"jsonrpc":"2.0","id":request,"result":{"ok":true,"requestId":request,"value":{"state":"stopped","activeRequestCount":0}}}),
                    );
                }
            }
        } else if invocation.method == "admin.worker.logs" && invocation.input.get("work").is_none()
        {
            match tokio::time::timeout(
                cli_worker::CONNECT_TIMEOUT,
                existing_hello(&WorkerEndpoint::for_home(&invocation.home)?, "global-admin"),
            )
            .await
            {
                Ok(Ok(Some(client))) => client,
                Ok(Err(error)) if error.kind() != io::ErrorKind::TimedOut => return Err(error),
                _ => {
                    let value = match memnive::worker_logs::read(
                        &PlatformPaths::for_home(&invocation.home)?.root.join("logs"),
                        &invocation.input,
                    ) {
                        Ok(value) => value,
                        Err(error) => {
                            return memnive::worker_logs::invalid_cursor_response(error, request);
                        }
                    };
                    return Ok(
                        json!({"jsonrpc":"2.0","id":request,"result":{"ok":true,"requestId":request,"value":value}}),
                    );
                }
            }
        } else {
            super::cli_worker::connect_admin(&invocation.home).await?
        };
        let credential = provider_credential(&invocation, &mut client).await?;
        let pending = client.request_with_credential(
            &invocation.method,
            invocation.input.clone(),
            request,
            credential
                .as_ref()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        if let Some(timeout) = request_timeout(&invocation.method, &invocation.input) {
            tokio::time::timeout(timeout, pending)
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker request timed out"))?
        } else {
            pending.await
        }
    };
    let Ok(signal) = super::shutdown_signal() else {
        return internal(&command, &request, json);
    };
    let spinner =
        (invocation.method == "admin.history.import" && !json && super::cli_ui::enabled())
            .then(|| super::cli_ui::Spinner::start(super::cli_history::IMPORT_PROGRESS));
    let reply = if invocation.method == "admin.history.import" {
        super::cli_history::import_with_signal(
            &invocation.home,
            invocation.input.clone(),
            &request,
            signal,
        )
        .await
    } else if invocation.restart_worker {
        let Some(reply) = run_restart(&invocation, &request, signal).await else {
            return 130;
        };
        reply
    } else {
        let response = async { checked_reply(&invocation.method, &result(&mut request).await?) };
        tokio::select! { _ = signal => return 130, reply = response => reply }
    };
    drop(spinner);
    let (mut data, mut issues, status) = match reply {
        Ok(reply) => reply,
        Err(error) => return worker_failure(&invocation, &request, &error),
    };
    if status == 0
        && invocation.method == "admin.scope.create"
        && invocation.input.get("logOf").is_some()
    {
        // Creation has already succeeded. Keep the ID even if the name lookup fails.
        let show = cli_setup::request(&invocation.home, "admin.scope.show", data.clone(), None);
        match tokio::time::timeout(Duration::from_secs(5), show).await {
            Ok(Ok(scope)) => data["name"] = scope["name"].clone(),
            _ => issues.push(json!({
                "severity":"warning", "code":"SCOPE_NAME_UNAVAILABLE", "category":"INTERNAL",
                "message":"The log Scope was created, but its name could not be retrieved.",
                "remediationCommand":format!("memnive admin scope show {}", data["scopeId"].as_str().expect("validated Scope ID"))
            })),
        }
    }
    if status == 0 && invocation.method == "admin.provider.list" {
        match cli_setup::request(
            &invocation.home,
            "admin.provider.credentials",
            json!({}),
            None,
        )
        .await
        {
            Ok(credentials) => crate::cli_provider::attach_states(&mut data, &credentials),
            Err(error) => return setup_failure(&invocation, &request, &error),
        }
    }
    if !json
        && status == 0
        && invocation.method == "admin.scope.list"
        && let Some(items) = data["items"].as_array_mut()
    {
        // A main Scope on another page is shown by its ID.
        let names: std::collections::HashMap<_, _> = items
            .iter()
            .filter_map(|s| Some((s["scopeId"].as_str()?.to_owned(), s["name"].clone())))
            .collect();
        for item in items {
            if let Some(id) = item["logOf"].as_str() {
                item["logOfName"] = names.get(id).cloned().unwrap_or_else(|| json!(id));
            }
        }
    }
    if !json && status == 0 {
        match invocation.method.as_str() {
            "system.work"
                if data["items"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()) =>
            {
                // Names are optional here; the signal was consumed above, so bound the wait.
                if let Ok(Ok(scopes)) = tokio::time::timeout(
                    Duration::from_secs(5),
                    cli_setup::scopes(&invocation.home),
                )
                .await
                {
                    let names: std::collections::HashMap<_, _> = scopes
                        .iter()
                        .filter_map(|scope| {
                            Some((scope["scopeId"].as_str()?, scope["name"].as_str()?))
                        })
                        .collect();
                    for item in data["items"].as_array_mut().expect("validated work items") {
                        if let Some(name) = item["scopeId"].as_str().and_then(|id| names.get(id)) {
                            item["scopeName"] = json!(name);
                        }
                    }
                }
            }
            "admin.history.scan" => {
                for row in data["rows"].as_array_mut().into_iter().flatten() {
                    if let Some(path) = row["directory"].as_str() {
                        row["directory"] =
                            json!(super::cli_ui::short_path(&invocation.home, Path::new(path)));
                    }
                }
            }
            _ => (),
        }
    }
    output(
        &command,
        &request,
        &data,
        &issues,
        json,
        if status == 0 { "ok" } else { "error" },
    );
    status
}

/// Resolve names before a Scope-dependent preview or exact confirmation.
async fn scoped_preview(invocation: &mut Invocation, request: &str) -> Result<Option<Value>, u8> {
    match invocation.method.as_str() {
        "admin.knowledge.rebuild" | "admin.knowledge.rejudge" => {
            resolve_scope(invocation, request).await?;
            let (mut preview, _) = admin_preview(
                invocation,
                &invocation.method,
                invocation.input.clone(),
                request,
                &invocation.command,
            )
            .await?;
            // The confirmation belongs only in the execute request, never in CLI output.
            let confirmation = preview
                .as_object_mut()
                .and_then(|fields| fields.remove("confirmation"))
                .ok_or_else(|| internal(&invocation.command, request, invocation.json))?;
            if !invocation.dry_run {
                invocation.input["mode"] = json!("execute");
                invocation.input["confirmation"] = confirmation;
            }
            Ok(Some(preview))
        }
        "admin.scope.delete" => {
            resolve_scope(invocation, request).await?;
            let input = json!({"scopeId": invocation.input["scopeId"]});
            let (preview, _) = admin_preview(
                invocation,
                "admin.scope.delete.preview",
                input,
                request,
                &invocation.command,
            )
            .await?;
            bind_scope_deletion(&mut invocation.input, &preview);
            if let Some(confirmation) = &mut invocation.confirmation {
                confirmation.set_scope_name(&preview, &mut invocation.input);
            }
            Ok(Some(preview))
        }
        "admin.data.purge" | "admin.knowledge.delete" => {
            resolve_scope(invocation, request).await?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Previews can inspect as much data as the change itself.
async fn admin_preview(
    invocation: &Invocation,
    method: &str,
    input: Value,
    request: &str,
    command: &str,
) -> Result<(Value, Vec<Value>), u8> {
    if !contract::operation_input(method, &input) {
        return Err(invocation.invalid_arguments(request));
    }
    let reply = async {
        let mut client = cli_worker::connect_admin(&invocation.home).await?;
        client
            .request(method, input, &Uuid::now_v7().to_string())
            .await
    };
    // Tokio's signal handler persists after the listener is dropped. Keep
    // the terminal's Ctrl-C action for a subsequent synchronous prompt.
    let will_prompt = !invocation.json
        && io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && needs_confirmation(invocation);
    let response = if will_prompt {
        reply.await
    } else {
        let signal = super::shutdown_signal()
            .map_err(|error| setup_failure(invocation, request, &error.into()))?;
        tokio::select! {
            () = signal => return Err(130),
            response = reply => response,
        }
    }
    .map_err(|error| setup_failure(invocation, request, &error.into()))?;
    let (value, issues, status) = checked_reply(method, &response)
        .map_err(|_| internal(&invocation.command, request, invocation.json))?;
    if status != 0 {
        output(command, request, &value, &issues, invocation.json, "error");
        return Err(status);
    }
    Ok((value, issues))
}

async fn timed_request(
    client: &mut WorkerIpcClient,
    method: &str,
    input: Value,
    request: &str,
    timeout: Duration,
) -> io::Result<AdminReply> {
    let reply = tokio::time::timeout(timeout, client.request(method, input, request))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker request timed out"))??;
    checked_reply(method, &reply)
}

async fn await_restart<T, E>(
    signal: impl Future<Output = ()>,
    stop_started: &Cell<bool>,
    restart: impl Future<Output = Result<T, E>>,
) -> Option<Result<T, E>> {
    tokio::pin!(restart);
    tokio::select! {
        biased;
        () = signal => {
            if !stop_started.get() {
                return None;
            }
            // An interrupt after stop must wait for start to finish. Report
            // any failure through the regular error path.
            restart.await.err().map(Err)
        }
        reply = &mut restart => Some(reply),
    }
}

#[derive(Debug)]
enum RestartFailure {
    Io(io::Error),
    Reply(AdminReply),
}

impl From<io::Error> for RestartFailure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

async fn run_restart(
    invocation: &Invocation,
    request: &str,
    signal: impl Future<Output = ()>,
) -> Option<io::Result<AdminReply>> {
    let paths = match PlatformPaths::for_home(&invocation.home) {
        Ok(paths) => paths,
        Err(error) => return Some(Err(error)),
    };
    let stop_started = Cell::new(false);
    tokio::pin!(signal);
    let result = await_restart(
        &mut signal,
        &stop_started,
        restart_worker(&paths, &invocation.input, request, &stop_started),
    )
    .await?;
    let (data, mut client) = match result {
        Ok(started) => started,
        Err(RestartFailure::Io(error)) => return Some(Err(error)),
        Err(RestartFailure::Reply(reply)) => return Some(Ok(reply)),
    };
    let warnings = tokio::select! {
        biased;
        () = &mut signal => return None,
        warnings = restart_credential_warning(&paths, &mut client) => warnings,
    };
    Some(Ok((data, warnings, 0)))
}

async fn restart_worker(
    paths: &PlatformPaths,
    stop_input: &Value,
    request: &str,
    stop_started: &Cell<bool>,
) -> Result<(Value, WorkerIpcClient), RestartFailure> {
    let home = &paths.home;
    cli_worker::require_initialized(home)?;
    let endpoint = WorkerEndpoint::for_paths(paths);
    let lease = match worker_owner(paths, &endpoint).await? {
        WorkerOwner::Running(mut client) => {
            let status = checked_reply(
                "admin.worker.status",
                &cli_setup::worker_status_reply(&mut client).await?,
            )?;
            if status.2 != 0 {
                return Err(RestartFailure::Reply(status));
            }
            let (_, process) = cli_setup::worker_process(&status.0)?;
            let timeout = stop_timeout(stop_input);
            stop_started.set(true);
            let stopped = timed_request(
                &mut client,
                "admin.worker.stop",
                stop_input.clone(),
                &Uuid::now_v7().to_string(),
                timeout + Duration::from_secs(5),
            )
            .await?;
            drop(client);
            if stopped.2 != 0 {
                return Err(RestartFailure::Reply(stopped));
            }
            let deadline = tokio::time::Instant::now() + timeout;
            cli_setup::wait_for_worker_exit(&process, deadline)
                .await
                .map_err(restart_exit_failure)?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            loop {
                match WorkerLease::acquire(paths) {
                    Ok(lease) => break lease,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        // The old Worker has exited, so a Worker that accepts
                        // a connection was started by another process. Other
                        // holders, such as an offline diagnosis, release the
                        // lease shortly. A Windows pipe still busy after
                        // this short probe is also served by a Worker.
                        let probe = tokio::time::timeout(
                            Duration::from_secs(1),
                            WorkerIpcClient::connect(&endpoint),
                        )
                        .await;
                        if !matches!(probe, Ok(Err(_))) {
                            return Err(restart_conflict());
                        }
                        if tokio::time::Instant::now() >= deadline {
                            return Err(error.into());
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        WorkerOwner::Vacant(Some(lease)) => lease,
        WorkerOwner::Vacant(None) => cli_setup::acquire_worker_lease(paths).await?,
    };
    let (mut client, launched_pid) = cli_worker::launch_owned_admin(home, &endpoint, lease).await?;
    if let Some(launched_pid) = launched_pid {
        let status = checked_reply(
            "admin.worker.status",
            &cli_setup::worker_status_reply(&mut client).await?,
        )?;
        if status.2 != 0 {
            return Err(RestartFailure::Reply(status));
        }
        verify_launched_worker(launched_pid, &status.0)?;
    }
    let reply = timed_request(
        &mut client,
        "admin.worker.start",
        json!({}),
        request,
        Duration::from_secs(30),
    )
    .await?;
    if reply.2 != 0 {
        return Err(RestartFailure::Reply(reply));
    }
    Ok((reply.0, client))
}

fn restart_exit_failure(error: io::Error) -> RestartFailure {
    if error.kind() != io::ErrorKind::TimedOut {
        return error.into();
    }
    RestartFailure::Reply((
        Value::Null,
        vec![json!({
            "severity":"error",
            "code":"DEADLINE_EXCEEDED",
            "category":"DEADLINE_EXCEEDED",
            "message":"The Worker accepted the stop request but has not exited yet. Run memnive worker restart again after it exits."
        })],
        75,
    ))
}

fn verify_launched_worker(launched_pid: u32, status: &Value) -> Result<(), RestartFailure> {
    let connected_pid = status["processId"]
        .as_u64()
        .ok_or_else(|| io::Error::other("Worker identity unavailable."))?;
    if connected_pid == u64::from(launched_pid) {
        return Ok(());
    }
    Err(restart_conflict())
}

fn restart_conflict() -> RestartFailure {
    RestartFailure::Reply((
        Value::Null,
        vec![json!({
            "severity":"error",
            "code":"CONFLICT",
            "category":"CONFLICT",
            "message":"Another process started the Worker first. Run memnive worker restart again."
        })],
        2,
    ))
}

async fn restart_credential_warning(
    paths: &PlatformPaths,
    client: &mut WorkerIpcClient,
) -> Vec<Value> {
    if memnive::WorkerSettings::read(paths).is_ok_and(|s| s.is_some_and(|s| s.is_client())) {
        return Vec::new();
    }
    let names = async {
        let list = cli_setup::request_on(client, "admin.provider.list", json!({}), None).await?;
        let credentials =
            cli_setup::request_on(client, "admin.provider.credentials", json!({}), None).await?;
        Ok::<_, cli_setup::Error>(provider_credentials::selected_provider_credentials(
            &list,
            &credentials,
        ))
    }
    .await;
    let Ok(names) = names else {
        return restart_credential_issues(
            &[],
            Err(io::Error::other("Could not check Worker credentials")),
        );
    };
    let mut usable = Vec::new();
    let mut unusable = Vec::new();
    for name in names {
        let Some(key) = std::env::var_os(&name).filter(|key| !key.is_empty()) else {
            continue;
        };
        if key.into_string().is_ok_and(|key| ApiKey::new(key).is_ok()) {
            usable.push(name);
        } else {
            unusable.push(name);
        }
    }
    let missing = async {
        let mut missing = Vec::new();
        for name in usable {
            let (value, _, status) = timed_request(
                client,
                "admin.provider.credential.check",
                json!({"kind":"environment","variableName":name}),
                &Uuid::now_v7().to_string(),
                Duration::from_secs(30),
            )
            .await?;
            if status != 0 {
                return Err(io::Error::other("Could not check Worker credentials"));
            }
            if value["state"] == "missing" {
                missing.push(name);
            }
        }
        Ok(missing)
    }
    .await;
    restart_credential_issues(&unusable, missing)
}

fn restart_credential_issues(unusable: &[String], missing: io::Result<Vec<String>>) -> Vec<Value> {
    let mut warnings = Vec::new();
    if !unusable.is_empty() {
        warnings.push(json!({
            "severity":"warning",
            "code":"CREDENTIAL_UNUSABLE",
            "category":"FAILED_PRECONDITION",
            "message":format!(
                "The following environment variables are set but cannot be used as API keys: {}. Set each one to the key itself, with no spaces or control characters, then run memnive worker restart again.",
                unusable.join(", ")
            )
        }));
    }
    match missing {
        Ok(missing) if !missing.is_empty() => warnings.push(json!({
            "severity":"warning",
            "code":"CREDENTIAL_MISSING",
            "category":"FAILED_PRECONDITION",
            "message":format!(
                "The Worker could not read the following environment variables: {}. Another process may have started the Worker first. Run memnive worker restart again from this environment.",
                missing.join(", ")
            )
        })),
        Ok(_) => (),
        Err(_) => warnings.push(json!({
            "severity":"warning",
            "code":"CREDENTIAL_CHECK_UNAVAILABLE",
            "category":"INTERNAL",
            "message":"The Worker restarted, but its credentials could not be checked. Review memnive provider ls and retry memnive worker restart from the shell containing your API keys."
        })),
    }
    warnings
}

fn worker_failure(invocation: &Invocation, request: &str, error: &io::Error) -> u8 {
    if let Some(denied) = cli_setup::Error::worker_access_denied(error) {
        setup_failure(invocation, request, &denied)
    } else if not_initialized(error) {
        not_initialized_failure(&invocation.command, request, invocation.json)
    } else {
        internal(&invocation.command, request, invocation.json)
    }
}

fn setup_failure(invocation: &Invocation, request: &str, error: &super::cli_setup::Error) -> u8 {
    if error.status == 130 {
        return 130;
    }
    if error.issues.is_empty() {
        if error.status == 64 {
            return argument_failure(&invocation.command, request, error, invocation.json);
        }
        return internal(&invocation.command, request, invocation.json);
    }
    output(
        &invocation.command,
        request,
        &error.data,
        &error.issues,
        invocation.json,
        "error",
    );
    error.status
}

async fn provider_credential(
    invocation: &Invocation,
    client: &mut WorkerIpcClient,
) -> io::Result<Option<(String, String)>> {
    if invocation.method != "admin.provider.test" {
        return Ok(None);
    }
    let credentials;
    let reference = if let Some(configuration) = invocation.input.get("configuration") {
        configuration.get("credential")
    } else {
        let Ok(found) =
            cli_setup::request_on(client, "admin.provider.credentials", json!({}), None).await
        else {
            // The test request reports the same failure with its reason.
            return Ok(None);
        };
        credentials = found;
        provider_credentials::provider_credential_reference(
            &credentials,
            invocation.input["providerId"]
                .as_str()
                .expect("validated provider ID"),
        )
    };
    environment_credential(reference, |name| std::env::var(name).ok()).map_err(io::Error::other)
}
pub(super) fn environment_credential(
    reference: Option<&Value>,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Result<Option<(String, String)>, &'static str> {
    let Some(reference) = reference else {
        return Ok(None);
    };
    let name = reference["variableName"]
        .as_str()
        .ok_or("INVALID_ARGUMENT")?;
    Ok(lookup(name)
        .filter(|v| !v.is_empty() && v.encode_utf16().count() <= 16384 && !v.contains('\0'))
        .map(|value| (name.into(), value)))
}

fn preview_before_confirmation(invocation: &Invocation) -> bool {
    matches!(
        invocation.method.as_str(),
        "admin.backup.restore" | "admin.persona.discard" | "admin.data.purge"
    ) && invocation.input["abandon"] != true
}

fn confirm_invocation(invocation: &Invocation) -> cli_setup::Result<bool> {
    let Some(confirmation) = &invocation.confirmation else {
        return Ok(true);
    };
    if !needs_confirmation(invocation) {
        return Ok(true);
    }
    let interactive = !invocation.json && io::stdin().is_terminal() && io::stderr().is_terminal();
    let mut answer = String::new();
    let answer = if interactive && confirmation.can_prompt() {
        let suffix = match confirmation {
            Confirmation::Ordinary { .. } => " [y/N] ",
            Confirmation::Exact { .. } => ": ",
        };
        eprint!("{}{suffix}", text(&confirmation.prompt()));
        let _ = io::stderr().flush();
        io::stdin().read_line(&mut answer).ok().map(|_| {
            let answer = answer.strip_suffix('\n').unwrap_or(&answer);
            answer.strip_suffix('\r').unwrap_or(answer)
        })
    } else {
        None
    };
    confirmation.check(answer, interactive).map_err(|message| cli_setup::Error {
        issues: vec![json!({"severity":"error","category":"FAILED_PRECONDITION","code":"CONFIRMATION_REQUIRED","message":message})],
        status: 2,
        message,
        data: Box::new(Value::Null),
    })
}

fn cancelled_confirmation() -> u8 {
    let message = "Cancelled. Nothing was changed.";
    if super::cli_ui::enabled() {
        let _ = cliclack::outro_cancel(message);
    } else {
        eprintln!("{message}");
    }
    130
}

fn needs_confirmation(invocation: &Invocation) -> bool {
    !invocation.dry_run
        && invocation
            .confirmation
            .as_ref()
            .is_some_and(|c| !c.accepts(None, false))
}
pub(super) fn affirmative(answer: &str) -> bool {
    matches!(
        answer
            .trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{0085}'))
            .to_ascii_lowercase()
            .as_str(),
        "y" | "yes"
    )
}

fn strip_restore_confirmation(input: &mut Value) {
    if let Some(fields) = input.as_object_mut() {
        fields.remove("confirmedBackupId");
        fields.remove("confirmedPersonaIds");
        fields.remove("confirmedManifestDigest");
        fields.remove("expectedConfigRevision");
    }
}

fn bind_scope_deletion(input: &mut Value, preview: &Value) {
    // Keep an explicit --input confirmation bound to its original preview.
    if input.get("expectedConfigRevision").is_none() && input.get("expectedLogScopeId").is_none() {
        input["expectedConfigRevision"] = preview["configRevision"].clone();
        input["expectedLogScopeId"] = preview["logScope"]["scopeId"].clone();
    }
}

fn bind_bundle_restore(input: &mut Value, plan: &Value) {
    if plan["backup"]["format"] != "local-bundle" {
        return;
    }
    // Preserve explicit --input values so the Worker can reject a stale plan.
    for (key, field) in [
        ("expectedConfigRevision", "configRevision"),
        ("confirmedManifestDigest", "manifestDigest"),
    ] {
        if input.get(key).is_none() {
            input[key] = plan[field].clone();
        }
    }
}

fn bind_persona_discard(input: &mut Value, plan: &Value) {
    input["confirmedPersonaIds"] = plan["discardPersonas"].clone();
    input["expectedConfigRevision"] = plan["configRevision"].clone();
}

fn complete_exact_confirmation(confirmation: &Option<Confirmation>, input: &mut Value) {
    if let Some(Confirmation::Exact {
        action, expected, ..
    }) = confirmation
    {
        let Some(field) = action.field() else {
            return;
        };
        input[field] = match action {
            ExactAction::PurgeData => input["scopeId"].clone(),
            _ => json!(expected),
        };
    }
}

async fn resolve_scope(invocation: &mut Invocation, request: &str) -> Result<(), u8> {
    if invocation.unresolved_scope.is_none() {
        return Ok(());
    }
    let scopes = cli_setup::scopes(&invocation.home)
        .await
        .map_err(|error| setup_failure(invocation, request, &error))?;
    apply_scope(invocation, &scopes, request)
}

fn apply_scope(invocation: &mut Invocation, scopes: &[Value], request: &str) -> Result<(), u8> {
    let Some(field) = invocation.unresolved_scope.take() else {
        return Ok(());
    };
    let value = &invocation.input[field];
    let Some(scope) = scopes
        .iter()
        .find(|scope| scope["scopeId"] == *value)
        .or_else(|| scopes.iter().find(|scope| scope["name"] == *value))
    else {
        let value = value.as_str().unwrap_or_default();
        if Uuid::try_parse(value).is_ok() {
            return Ok(());
        }
        let issue = json!({
            "severity":"error", "category":"NOT_FOUND", "code":"NOT_FOUND",
            "message":format!("No Scope is named {value}."),
            "remediationCommand":"memnive admin scope ls"
        });
        output(
            &invocation.command,
            request,
            &Value::Null,
            &[issue],
            invocation.json,
            "error",
        );
        return Err(2);
    };
    invocation.input[field] = scope["scopeId"].clone();
    if invocation.method == "admin.data.purge" && invocation.dry_run {
        invocation.input["confirmedScopeId"] = scope["scopeId"].clone();
    } else if matches!(
        invocation.method.as_str(),
        "admin.data.purge" | "admin.knowledge.delete"
    ) && let Some(confirmation) = &mut invocation.confirmation
    {
        confirmation.set_scope_name(scope, &mut invocation.input);
    }
    Ok(())
}

/// The Worker was not started because setup has not initialized this home.
fn not_initialized(error: &io::Error) -> bool {
    error.get_ref().is_some_and(
        <dyn std::error::Error + std::marker::Send + std::marker::Sync + 'static>::is::<
            memnive::host_setup::NotInitialized,
        >,
    )
}

fn not_initialized_failure(command: &str, request: &str, json: bool) -> u8 {
    failure(
        command,
        request,
        "FAILED_PRECONDITION",
        "DATABASE_NOT_INITIALIZED",
        "Memnive has not been initialized.",
        json,
    );
    2
}

fn internal(command: &str, request: &str, json: bool) -> u8 {
    let (stdout, stderr) = error_text(
        command,
        request,
        "The command could not be completed.",
        None,
        json,
        true,
        &chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    );
    print!("{stdout}");
    eprint!("{stderr}");
    70
}
pub(super) fn argument_failure(
    command: &str,
    request: &str,
    error: &cli_setup::Error,
    json: bool,
) -> u8 {
    let (stdout, stderr) = error_text(
        command,
        request,
        &error.message,
        error
            .issues
            .first()
            .and_then(|i| i["remediationCommand"].as_str()),
        json,
        false,
        &chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    );
    print!("{stdout}");
    eprint!("{stderr}");
    error.status
}
fn error_text(
    command: &str,
    request: &str,
    message: &str,
    remediation: Option<&str>,
    json: bool,
    internal: bool,
    generated: &str,
) -> (String, String) {
    if json {
        let code = if internal {
            "INTERNAL"
        } else {
            "INVALID_ARGUMENT"
        };
        let mut issue = json!({"severity":"error","code":code,"category":code,"message":message});
        if let Some(command) = remediation {
            issue["remediationCommand"] = json!(command);
        }
        return render(
            command,
            request,
            &Value::Null,
            &[issue],
            true,
            "error",
            generated,
        );
    }
    let message = if internal {
        format!("{message} Request ID: {request}")
    } else {
        message.into()
    };
    let command = command.strip_suffix(" preview").unwrap_or(command);
    let remediation = remediation.map_or_default(|command| format!("  {}\n", text(command)));
    let diagnose = if internal && command != "status --diagnose" {
        "  memnive status --diagnose\n"
    } else {
        ""
    };
    let command = command.trim_end_matches(" --diagnose");
    (
        String::new(),
        format!(
            "memnive: {}\n\nTry next:\n{remediation}{diagnose}  memnive {command} --help\n",
            text(&message)
        ),
    )
}
pub(super) fn failure(
    command: &str,
    request: &str,
    category: &str,
    code: &str,
    message: &str,
    json: bool,
) {
    output(
        command,
        request,
        &Value::Null,
        &[json!({"severity":"error","code":code,"category":category,"message":message})],
        json,
        "error",
    );
}
pub(super) fn output(
    command: &str,
    request: &str,
    data: &Value,
    issues: &[Value],
    json_mode: bool,
    outcome: &str,
) {
    let generated = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let (stdout, stderr) = render(
        command, request, data, issues, json_mode, outcome, &generated,
    );
    print!("{stdout}");
    eprint!("{stderr}");
}
fn render(
    command: &str,
    request: &str,
    data: &Value,
    issues: &[Value],
    json_mode: bool,
    outcome: &str,
    generated: &str,
) -> (String, String) {
    if json_mode {
        let command = command.strip_suffix(" --diagnose").unwrap_or(command);
        if command == "history scan" && outcome == "ok" {
            return (format!("{data}\n"), String::new());
        }
        return (
            format!(
                "{}\n",
                json!({"schemaVersion":1,"command":command,"generatedAt":generated,"requestId":request,"outcome":outcome,"data":data,"issues":issues})
            ),
            String::new(),
        );
    }
    let mut stdout = format!("Memnive {command}: {outcome}\n");
    if !issues.is_empty() {
        stdout.push_str("Issues:\n");
        for (i, issue) in issues.iter().enumerate() {
            for (j, (key, label)) in [
                ("severity", "Severity"),
                ("code", "Code"),
                ("category", "Category"),
                ("message", "Message"),
                ("details", "Details"),
                ("remediationCommand", "Remediation Command"),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(value) = issue.get(key) {
                    if j == 0 {
                        write!(stdout, "  {}. ", i + 1).expect("writing into a String cannot fail");
                    } else {
                        stdout.push_str("    ");
                    }
                    if value.is_object() || value.is_array() {
                        writeln!(stdout, "{label}:\n{}", format_data(value, "      "))
                            .expect("writing into a String cannot fail");
                    } else {
                        writeln!(stdout, "{label}: {}", format_data(value, ""))
                            .expect("writing into a String cannot fail");
                    }
                }
            }
        }
    }
    if !data.is_null() || issues.is_empty() {
        writeln!(stdout, "{}", display::command_data(command, data))
            .expect("writing into a String cannot fail");
    }
    if outcome == "error" {
        let code = issues
            .first()
            .and_then(|i| i["code"].as_str())
            .unwrap_or("");
        let current = format!(
            "memnive {}",
            command.strip_suffix(" preview").unwrap_or(command)
        );
        let help = format!("{} --help", current.trim_end_matches(" --diagnose"));
        let defaults: &[&str] = match code {
            "DATABASE_NOT_INITIALIZED" => &["memnive install"],
            "FAILED_PRECONDITION" => &["memnive status --diagnose"],
            "WORKER_STOPPED" | "WORKER_UNAVAILABLE" | "IPC_UNAVAILABLE" => &[
                "memnive status",
                "memnive worker start",
                "memnive status --diagnose",
            ],
            "INVALID_ARGUMENT"
            | "UNKNOWN_OPTION"
            | "CONFIRMATION_REQUIRED"
            | cli_setup::WORKER_ACCESS_DENIED => &[&help],
            _ => &["memnive status --diagnose", &help],
        };
        let mut commands = Vec::new();
        if let Some(remediation) = issues
            .first()
            .and_then(|i| i["remediationCommand"].as_str())
        {
            commands.push(remediation);
        } else if let Some(checks) = data["checks"].as_array() {
            for check in checks {
                if check["state"] == "error"
                    && let Some(command) = check["remediationCommand"].as_str()
                    && !commands.contains(&command)
                {
                    commands.push(command);
                }
            }
        }
        if command == "status --diagnose" {
            commands.retain(|candidate| *candidate != current);
        }
        for &default in defaults {
            if default != current && !commands.contains(&default) {
                commands.push(default);
            }
        }
        if commands.is_empty() {
            commands.push(&help);
        }
        (
            stdout,
            format!(
                "\nTry next:\n  {}\n",
                commands
                    .into_iter()
                    .map(text)
                    .collect::<Vec<_>>()
                    .join("\n  ")
            ),
        )
    } else {
        (stdout, String::new())
    }
}
pub(super) fn text(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c == '\n' {
                "\\n".into()
            } else if c == '\r' {
                "\\r".into()
            } else if c.is_control() {
                format!("\\u{:04x}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}
pub(super) fn format_data(value: &Value, indent: &str) -> String {
    match value {
        Value::Null => format!("{indent}None"),
        Value::String(s) => format!("{indent}{}", text(s)),
        Value::Number(_) => format!(
            "{indent}{}",
            std::str::from_utf8(&memnive::canonical::canonical_bytes(value))
                .expect("JSON number is ASCII")
        ),
        Value::Bool(_) => format!("{indent}{value}"),
        Value::Array(items) if !items.is_empty() => items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let line = format_data(item, &format!("{indent}  "));
                format!("{indent}{}. {}", i + 1, &line[indent.len() + 2..])
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(fields) if !fields.is_empty() => fields
            .iter()
            .map(|(key, value)| {
                let mut words = String::new();
                let mut previous = None;
                for c in key.chars() {
                    if c.is_ascii_uppercase()
                        && previous
                            .is_some_and(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                    {
                        words.push(' ');
                    }
                    words.push(if c == '_' { ' ' } else { c });
                    previous = Some(c);
                }
                let mut chars = words.chars();
                let label = chars.next().map_or(String::new(), |c| {
                    c.to_uppercase().collect::<String>() + chars.as_str()
                });
                if key == "pointer" && value == "" {
                    format!("{indent}Pointer: \"\"")
                } else if value.is_object() || value.is_array() {
                    format!(
                        "{indent}{}:\n{}",
                        text(&label),
                        format_data(value, &format!("{indent}  "))
                    )
                } else {
                    format!("{indent}{}: {}", text(&label), format_data(value, ""))
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => format!("{indent}None"),
    }
}

#[cfg(test)]
mod request_tests;
#[cfg(test)]
#[path = "cli_admin_tests.rs"]
mod tests;

enum WorkerOwner {
    Running(WorkerIpcClient),
    Vacant(Option<WorkerLease>),
}

/// Connects to the Worker that owns this home without launching one. A Worker
/// that holds ownership but does not answer yet is starting or stopping, so
/// this waits until it answers or hands off its lease. A missing run directory
/// can be reported as vacant without creating any files.
async fn worker_owner(paths: &PlatformPaths, endpoint: &WorkerEndpoint) -> io::Result<WorkerOwner> {
    let deadline = tokio::time::Instant::now() + super::cli_worker::CONNECT_TIMEOUT;
    let timed_out = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "The memory worker did not become ready.",
        )
    };
    loop {
        match tokio::time::timeout_at(deadline, existing_hello(endpoint, "global-admin")).await {
            Ok(Ok(Some(client))) => return Ok(WorkerOwner::Running(client)),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(timed_out()),
        }
        // A Worker creates the run directory before it takes ownership.
        if !paths.root.join("run").is_dir() {
            return Ok(WorkerOwner::Vacant(None));
        }
        match WorkerLease::acquire(paths) {
            Ok(lease) => return Ok(WorkerOwner::Vacant(Some(lease))),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(e),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(timed_out());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
async fn existing_hello(
    endpoint: &WorkerEndpoint,
    kind: &str,
) -> io::Result<Option<memnive::ipc::WorkerIpcClient>> {
    let handshake = async {
        let mut client = WorkerIpcClient::connect(endpoint).await?;
        let reply = client
            .request(
                "system.hello",
                json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"}}),
                &Uuid::now_v7().to_string(),
            )
            .await?;
        if reply.get("error").is_some() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Worker hello rejected",
            ));
        }
        Ok(client)
    };
    match handshake.await {
        Ok(client) => Ok(Some(client)),
        Err(error) if stopped_transport(&error) => Ok(None),
        Err(error) => Err(error),
    }
}
fn stopped_transport(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
    )
}
async fn stopped_system(invocation: &Invocation) -> io::Result<Value> {
    if invocation.method == "system.status" {
        super::cli_worker::require_initialized(&invocation.home)?;
        let ingestion = memnive::capture::Store::for_home(&invocation.home)?.ingestion()?;
        let mut data = json!({
            "workerState":"stopped", "storage":{"state":"unavailable","reason":"CAPABILITY_UNAVAILABLE"},
            "capabilities":{"fts":"unavailable","vector":"unavailable"},
            "providerHealth":[], "work":{"pending":false,"running":false,"blocked":false},
            "ingestion":ingestion, "reasons":["WORKER_STOPPED"],
        });
        let paths = memnive::platform::PlatformPaths::for_home(&invocation.home)?;
        if memnive::WorkerSettings::read(&paths)?.is_some_and(|settings| settings.is_client()) {
            data["upstream"] =
                json!({"state":"unchecked","clientVersion":env!("CARGO_PKG_VERSION")});
            data["local"] = json!({"workerState":"stopped","ingestion":ingestion});
        }
        return Ok(data);
    }
    memnive::Worker::diagnose_offline(&invocation.home)
        .await
        .map_err(|error| match error {
            memnive::RuntimeError::Io(error) => error,
            error => io::Error::other(error),
        })
}
async fn work_details(
    client: &mut WorkerIpcClient,
    filter: &Value,
    data: &mut Value,
) -> cli_setup::Result<()> {
    let work = cli_setup::request_on(client, "system.work", filter.clone(), None).await?;
    let items = work["items"].as_array().expect("validated work items");
    let scopes = if items.iter().any(|row| row["blocked"].is_object()) {
        cli_setup::list_scopes(&mut async |method, input| {
            cli_setup::request_on(client, method, input, None).await
        })
        .await
        .unwrap_or_default()
    } else {
        vec![]
    };
    add_work_details(data, items, &scopes);
    Ok(())
}

fn add_work_details(data: &mut Value, items: &[Value], scopes: &[Value]) {
    use memnive::status_command::{Issue, Kind, ReadScope, command};
    let names: std::collections::HashMap<_, _> = scopes
        .iter()
        .filter_map(|scope| Some((scope["scopeId"].as_str()?, scope["name"].as_str()?)))
        .collect();
    let denied_vectors: std::collections::HashMap<_, _> = items
        .iter()
        .filter(|item| {
            item["kind"] == "vector"
                && item["blocked"]["code"] == memnive::SCOPE_PERMISSION_REQUIRED
        })
        .map(|item| {
            (
                item["scopeId"].as_str().expect("validated Scope ID"),
                Kind::from_item(item),
            )
        })
        .collect();
    let mut denied = vec![];
    let mut blocked = vec![];
    let mut permissions = std::collections::HashSet::new();
    for item in items {
        let Some(code) = item["blocked"]["code"].as_str() else {
            continue;
        };
        let id = item["scopeId"].as_str().expect("validated Scope ID");
        let scope = ReadScope {
            id,
            name: names.get(id).copied().unwrap_or(id),
        };
        let kind = Kind::from_item(item);
        let mut row = json!({"scopeId":id,"scopeName":scope.name,"kind":item["kind"],"code":code});
        if code == memnive::SCOPE_PERMISSION_REQUIRED {
            // A single grant covers every stage or subject of this capability.
            if item["pending"]["count"].as_u64().is_some_and(|n| n > 0)
                && permissions.insert((id, kind.capability()))
            {
                row["remediationCommand"] = json!(command(Issue::Permission { scope, kind }));
                denied.push(row);
            }
        } else {
            row["operation"] = json!(kind.to_string());
            let issue = Issue::blocked(
                scope,
                kind,
                code,
                item["blocked"]["values"]["count"].as_u64(),
                denied_vectors.get(id).copied(),
            );
            if let Some(fix) = command(issue) {
                row["remediationCommand"] = json!(fix);
            }
            blocked.push(row);
        }
    }
    data["work"]["noPermission"] = Value::Array(denied);
    data["work"]["blockedItems"] = Value::Array(blocked);
}

fn status_commands(data: &mut Value, home: Option<&Path>) {
    use memnive::status_command::{Issue, command};
    let reasons = data["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| Some((v.as_str()?, None)));
    let failures = data["providerHealth"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|provider| {
            Some((
                provider["observation"]["failureCode"].as_str()?,
                provider["capability"].as_str(),
            ))
        });
    let fixes: Vec<_> = reasons
        .chain(failures)
        .filter_map(|(code, capability)| {
            let fix = command(Issue::Reason(code, capability))?;
            Some(json!({"code":code,"capability":capability,"remediationCommand":fix}))
        })
        .collect();
    if !fixes.is_empty() {
        data["remediations"] = Value::Array(fixes);
    }
    if let Some(home) = home {
        let prefix = format!(
            "memnive --home {}",
            super::cli_ui::shell_quote(&home.to_string_lossy())
        );
        for path in ["/work/noPermission", "/work/blockedItems", "/remediations"] {
            let Some(rows) = data.pointer_mut(path).and_then(Value::as_array_mut) else {
                continue;
            };
            for row in rows {
                if let Some(command) = row["remediationCommand"].as_str() {
                    row["remediationCommand"] = json!(command.replacen("memnive", &prefix, 1));
                }
            }
        }
    }
}

async fn run_system(invocation: &mut Invocation, request: &str) -> u8 {
    let result = async {
        let endpoint = WorkerEndpoint::for_home(&invocation.home)
            .map_err(|_| internal(&invocation.command, request, invocation.json))?;
        if let Some(mut client) = existing_hello(&endpoint, "system-read")
            .await
            .map_err(|error| worker_failure(invocation, request, &error))?
        {
            if invocation.unresolved_scope.is_some() {
                let scopes = cli_setup::list_scopes(&mut async |method, input| {
                    cli_setup::request_on(&mut client, method, input, None).await
                })
                .await
                .map_err(|error| setup_failure(invocation, request, &error))?;
                apply_scope(invocation, &scopes, request)?;
            }
            if !contract::operation_input(&invocation.method, &invocation.input) {
                return Err(invocation.invalid_arguments(request));
            }
            match client
                .request(&invocation.method, invocation.input.clone(), request)
                .await
            {
                Ok(reply) => return Ok((reply, Some(client))),
                Err(error) if stopped_transport(&error) => {}
                Err(_) => return Err(internal(&invocation.command, request, invocation.json)),
            }
        }
        let value = stopped_system(invocation)
            .await
            .map_err(|error| worker_failure(invocation, request, &error))?;
        Ok((
            json!({"result":{"ok":true,"requestId":request,"value":value}}),
            None,
        ))
    };
    let (reply, client) = match tokio::time::timeout(Duration::from_secs(30), result).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(status)) => return status,
        Err(_) => return internal(&invocation.command, request, invocation.json),
    };
    let Some((mut data, mut issues, mut status)) = interpret_reply(&invocation.method, &reply)
    else {
        return internal(&invocation.command, request, invocation.json);
    };
    if status == 0 && invocation.method == "system.status" {
        use memnive::release::{Paths, installer_environment};
        if let Some(mut client) = client
            && data["storage"]["state"] == "available"
        {
            // Optional details must not turn a successful status into a failure.
            let details = tokio::time::timeout(
                Duration::from_secs(5),
                work_details(&mut client, &invocation.input, &mut data),
            )
            .await;
            if !matches!(details, Ok(Ok(()))) {
                data["work"]["detailsUnavailable"] = json!(true);
            }
        }
        status_commands(
            &mut data,
            invocation
                .explicit_home
                .then_some(invocation.home.as_path()),
        );
        data["runtime"] = installer_environment()
            .map_err(io::Error::from)
            .and_then(|env| Paths::new(&invocation.home, &env))
            .and_then(|paths| paths.status())
            .unwrap_or_else(|error| json!({"state":"unavailable","reason":error.to_string(),
                "preservedData":PlatformPaths::for_home(&invocation.home).ok().map(|paths| paths.root)}));
    }
    if status == 0 {
        if let Ok(Some(settings)) = memnive::platform::PlatformPaths::for_home(&invocation.home)
            .and_then(|paths| memnive::WorkerSettings::read(&paths))
            && settings.registration().is_some()
        {
            data["remote"] = json!({"registered":true,"mode":if settings.is_client() {"online"} else {"offline"}});
        }
        let environment = match memnive::process_environment::read() {
            Ok(environment) => environment,
            Err(error) => return setup_failure(invocation, request, &error.into()),
        };
        let directory = std::env::current_dir().and_then(std::fs::canonicalize).ok();
        add_host_diagnostics(
            &invocation.home,
            directory.as_deref(),
            &environment,
            invocation.method == "system.diagnose",
            &mut data,
        )
        .await;
    }
    let mut state = if status == 0 { "ok" } else { "error" };
    if status == 0 && invocation.method == "system.diagnose" {
        if data["checks"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["state"] == "error"))
        {
            status = 2;
            state = "error";
        } else if data["checks"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["state"] == "warning"))
        {
            status = 1;
            state = "warning";
        }
    }
    if status == 0
        && data["workerState"] != "stopped"
        && data["reasons"].as_array().is_some_and(|r| !r.is_empty())
    {
        status = 1;
        state = "warning";
    }
    if let Some(message) = memnive::release::update_check::notice(&invocation.home) {
        issues.push(json!({
            "severity":"warning",
            "code":"UPDATE_AVAILABLE",
            "message":message,
            "remediationCommand":"memnive update"
        }));
    }
    output(
        &invocation.command,
        request,
        &data,
        &issues,
        invocation.json,
        state,
    );
    status
}

async fn add_host_diagnostics(
    home: &Path,
    directory: Option<&Path>,
    environment: &std::collections::BTreeMap<String, String>,
    diagnose: bool,
    data: &mut Value,
) {
    let mut hosts = memnive::host_setup::host_status(home, directory, environment).await;
    if !diagnose && let Ok(hosts) = &mut hosts {
        let stopped = data["workerState"] == "stopped";
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for host in hosts.values_mut() {
            let Some(grant) = host.get_mut("directory") else {
                continue;
            };
            if !grant["access"]["readScopes"]
                .as_array()
                .is_some_and(|names| !names.is_empty())
            {
                continue;
            }
            if !stopped
                && let Ok(Ok(session)) =
                    tokio::time::timeout_at(deadline, work_session(home, &grant["access"])).await
                && !session["diagnostics"]
                    .as_array()
                    .expect("validated diagnostics")
                    .iter()
                    .any(|item| item["code"] == "STORAGE_UNAVAILABLE")
            {
                apply_work_session(grant, &session);
            } else {
                grant["scopeCheck"] = json!("unchecked");
                grant["scopeMessage"] = json!(if stopped {
                    "Worker stopped. Configured Scopes could not be verified."
                } else {
                    "Worker unavailable. Configured Scopes could not be verified."
                });
            }
        }
    }
    merge_host_diagnostics(hosts, directory, diagnose, data);
}

async fn work_session(home: &Path, access: &Value) -> cli_setup::Result<Value> {
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"cli"},"memoryAccess":access});
    let mut client =
        cli_worker::connect_wait(&WorkerEndpoint::for_home(home)?, hello, false).await?;
    cli_setup::request_on(&mut client, "session.get", json!({"workOnly":true}), None).await
}

fn apply_work_session(grant: &mut Value, session: &Value) {
    let access = &mut grant["access"];
    for key in ["readScopes", "writeScopes"] {
        let scopes = session[key].as_array().expect("validated session scopes");
        access[key]
            .as_array_mut()
            .expect("configured scopes")
            .retain(|name| scopes.iter().any(|scope| scope["name"] == *name));
    }
    for key in ["writeScope", "captureScope"] {
        if session[key].is_null() {
            access
                .as_object_mut()
                .expect("configured access")
                .remove(key);
        }
    }
    grant["scopeCheck"] = json!("checked");
    grant["diagnostics"] = session["diagnostics"].clone();
    grant["captureEnabled"] = json!(grant["captureEnabled"] == true && session["capture"] == true);
}

fn merge_host_diagnostics(
    hosts: io::Result<serde_json::Map<String, Value>>,
    directory: Option<&Path>,
    diagnose: bool,
    data: &mut Value,
) {
    let skipped_claude = directory.is_none() && hosts.is_ok();
    let hosts = hosts.unwrap_or_else(|error| {
        serde_json::Map::from_iter([(
            "claude-code".into(),
            json!({"state":"unavailable","message":error.to_string()}),
        )])
    });
    if diagnose {
        let checks = data["checks"].as_array_mut().expect("diagnose checks");
        if !skipped_claude
            && let Some(claude) = hosts.get("claude-code")
            && claude["state"] == "unavailable"
        {
            checks.push(
                json!({"id":"claude-code.integration","state":"error","message":claude["message"]}),
            );
        }
        for host in hosts.values() {
            if let Some(items) = host["checks"].as_array() {
                checks.extend_from_slice(items);
            }
        }
    }
    if let Some(claude) = hosts.get("claude-code") {
        data["claudeCode"] = claude.clone();
    }
    data["hosts"] = Value::Object(hosts);
}

async fn follow_worker_logs(invocation: &Invocation, id: &mut String) -> io::Result<Value> {
    let paths = PlatformPaths::for_home(&invocation.home)?;
    let mut input = invocation.input.clone();
    let directory = paths.root.join("logs");
    let mut first = true;
    loop {
        let page = match memnive::worker_logs::read_worker_log_follow_page(
            &directory, &mut input, first,
        ) {
            Ok(page) => page,
            Err(error) if first => return memnive::worker_logs::invalid_cursor_response(error, id),
            Err(error) => return Err(error),
        };
        if first || !page["items"].as_array().unwrap().is_empty() {
            output(&invocation.command, id, &page, &[], invocation.json, "ok");
        }
        first = false;
        if let Some(cursor) = page.get("nextCursor") {
            input["cursor"] = cursor.clone();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        *id = Uuid::now_v7().to_string();
    }
}
