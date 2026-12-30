use super::cli_args::{Hook, HookHost, MemoryCall};
use memnive::{
    capture::{
        Store,
        persona::{Action, ContextRequest},
        remote_persona::RemotePrompt,
    },
    directory_settings::{self, DirectorySettings},
    hook::{self, CaptureKind, Host},
    ipc::WorkerIpcClient,
    process_environment::InvalidEnvironment,
};
use memnive_protocol::access::PersonaSelection;
use serde_json::{Value, json};
use std::{io, path::Path, time::Duration};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

pub(crate) const OPERATIONS: &[&str] = &[
    "memory.search",
    "memory.find",
    "memory.context",
    "memory.recent",
    "memory.remembered",
    "memory.related",
    "memory.get",
    "memory.sources",
    "memory.export",
    "profile.list",
    "profile.history",
    "topic.list",
    "memory.remember",
    "memory.forget",
    "topic.rebuild",
    "session.get",
];
pub(super) async fn run(home: &Path, args: MemoryCall) -> u8 {
    match call(home, &args).await {
        Ok(result) => {
            println!("{result}");
            u8::from(!(result["ok"] == true && result["value"]["state"] != "changed"))
        }
        Err(error) => {
            if let Some(status) = super::report_worker_access_denied(&error) {
                return status;
            }
            let message = if let Some(cause) = error
                .get_ref()
                .and_then(|source| source.downcast_ref::<InvalidEnvironment>())
            {
                format!(
                    "{}: {}",
                    InvalidEnvironment::REASON,
                    super::cli_admin::text(&cause.to_string())
                )
            } else if error.kind() == io::ErrorKind::InvalidInput {
                error.to_string()
            } else {
                "The command could not be completed.".to_owned()
            };
            eprintln!("memnive call: {message}");
            1
        }
    }
}

#[derive(Default)]
struct HookStats {
    nudge_units: usize,
    context_units: usize,
    metrics: Option<hook::ContextMetrics>,
}

fn write_hook(
    writer: impl io::Write,
    mut diagnostics: impl io::Write,
    output: &Value,
    stats: &HookStats,
) -> io::Result<()> {
    let serialized = output.to_string();
    let metrics = stats
        .metrics
        .as_ref()
        .map_or_else(String::new, |m| format!(" metrics={}", json!(m)));
    let _ = writeln!(
        diagnostics,
        "memnive hook output: jsonBytes={} nudgeUnits={} contextUnits={}{metrics}",
        serialized.len(),
        stats.nudge_units,
        stats.context_units
    );
    super::terminal_write(writer, format_args!("{serialized}\n"))
}

pub(super) fn print_hook(output: &Value) -> u8 {
    super::finish_stdout(write_hook(
        io::stdout().lock(),
        io::stderr().lock(),
        output,
        &HookStats::default(),
    ));
    0
}

enum Confirmation {
    Local(ContextRequest),
    Remote(RemotePrompt, Uuid),
}
struct HookResponse {
    output: Value,
    stats: HookStats,
    confirmation: Option<Confirmation>,
}

impl Default for HookResponse {
    fn default() -> Self {
        Self {
            output: json!({}),
            stats: HookStats::default(),
            confirmation: None,
        }
    }
}

impl HookResponse {
    fn write_to(self, home: &Path, writer: impl io::Write) -> io::Result<()> {
        // terminal_write flushes the entire JSON response before we sign delivery.
        let written = write_hook(writer, io::stderr().lock(), &self.output, &self.stats);
        if let Some(confirmation) = self.confirmation
            && let Ok(store) = Store::for_home(home)
        {
            match confirmation {
                Confirmation::Local(request) if written.is_ok() => {
                    let _ = store.confirm_context(&request);
                }
                Confirmation::Remote(request, ticket) => {
                    let _ = store.finish_remote_context(request, written.is_ok().then_some(ticket));
                }
                Confirmation::Local(_) => (),
            }
        }
        written
    }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid command arguments")
}
async fn read_input() -> io::Result<Value> {
    serde_json::from_slice(&read_input_bytes().await?).map_err(|_| invalid())
}

async fn read_input_bytes() -> io::Result<Vec<u8>> {
    let limit = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES as u64;
    let mut bytes = Vec::new();
    super::cli_mcp::stdin()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Input exceeds 8 MiB.",
        ));
    }
    Ok(bytes)
}

// Stdout suppresses invalid-handle errors. A duplicate pins the actual
// destination across Hook I/O and File reports write failures normally.
fn hook_stdout() -> Option<std::fs::File> {
    #[cfg(unix)]
    {
        use std::{
            io::IsTerminal,
            os::{fd::AsFd, unix::fs::FileTypeExt},
        };
        let file = std::fs::File::from(io::stdout().as_fd().try_clone_to_owned().ok()?);
        // The runtime can replace a closed descriptor with /dev/null.
        let kind = file.metadata().ok()?.file_type();
        (kind.is_fifo() || kind.is_socket() || kind.is_file() || file.is_terminal()).then_some(file)
    }
    #[cfg(windows)]
    {
        use std::io::IsTerminal;
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
        };
        let stdout = io::stdout();
        let handle = stdout.as_raw_handle();
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let file = std::fs::File::from(stdout.as_handle().try_clone_to_owned().ok()?);
        // NUL is a character device like a console, but is not a terminal.
        // SAFETY: file owns the duplicated handle for the duration of the call.
        let kind = unsafe { GetFileType(file.as_raw_handle()) };
        (matches!(kind, FILE_TYPE_DISK | FILE_TYPE_PIPE) || file.is_terminal()).then_some(file)
    }
}

pub(super) async fn run_hook(home: &Path, args: Hook) -> u8 {
    let stdout = hook_stdout();
    let response = capture(home, args).await.unwrap_or_default();
    finish_hook(home, response, stdout)
}

fn finish_hook(home: &Path, response: HookResponse, stdout: Option<std::fs::File>) -> u8 {
    if response.confirmation.is_some()
        && let Some(file) = stdout
    {
        super::finish_stdout(response.write_to(home, file));
        0
    } else {
        if let Some(Confirmation::Remote(request, _)) = response.confirmation
            && let Ok(store) = Store::for_home(home)
        {
            let _ = store.finish_remote_context(request, None);
        }
        super::finish_stdout(write_hook(
            io::stdout().lock(),
            io::stderr().lock(),
            &response.output,
            &response.stats,
        ));
        0
    }
}

async fn capture(home: &Path, args: Hook) -> io::Result<HookResponse> {
    let host = match args.host {
        Some(HookHost::ClaudeCode) => Host::ClaudeCode,
        Some(HookHost::Gemini) => Host::Gemini,
        Some(HookHost::Agy) => Host::Agy,
        None => Host::Codex,
    };
    if std::env::var_os("MEMNIVE_NO_CAPTURE").is_some_and(|value| value == "1") {
        read_input_bytes().await?;
        return Ok(Default::default());
    }
    let input = read_input().await?;
    if !input.is_object() {
        return Err(invalid());
    }
    let registered = memnive::host_setup::integrations(home)
        .ok()
        .is_some_and(|records| {
            registered_hook(&records, host.source(), args.connection.as_deref())
        });
    if !registered {
        return Ok(Default::default());
    }
    let claude_project = if host == Host::ClaudeCode {
        std::env::var("CLAUDE_PROJECT_DIR").ok()
    } else {
        None
    };
    let selection = args.selection.selection().unwrap_or_else(|error| {
        eprintln!("memnive hook: {error}");
        PersonaSelection::Disabled
    });
    capture_hook(
        home,
        HookProfile {
            host,
            claude_project: claude_project.as_deref(),
            selection,
        },
        &input,
        capture_settings,
        async |home, hello| super::cli_worker::connect_hello(home, hello).await.is_ok(),
        persona_context,
    )
    .await
}

async fn call(home: &Path, args: &MemoryCall) -> io::Result<Value> {
    let mut input = match &args.input {
        Some(text) => serde_json::from_str(text).map_err(|_| invalid())?,
        None => read_input().await?,
    };
    let export_budget = if args.operation == "memory.export" {
        Some(memnive::memory_export::take_budget(&mut input)?)
    } else {
        None
    };
    let directory = std::env::current_dir()?;
    let settings = directory_settings::read_for_call(
        home,
        &directory,
        &memnive::process_environment::read()?,
        Duration::from_secs(15),
    )
    .await?;
    call_with_settings(
        args,
        input,
        export_budget,
        &directory,
        &settings,
        async |hello| super::cli_worker::connect_hello(home, hello).await,
    )
    .await
}

async fn call_with_settings(
    args: &MemoryCall,
    input: Value,
    export_budget: Option<usize>,
    directory: &Path,
    settings: &DirectorySettings,
    connect: impl AsyncFnOnce(Value) -> io::Result<WorkerIpcClient>,
) -> io::Result<Value> {
    let scope_field = match args.operation.as_str() {
        "memory.remember" | "memory.forget" | "topic.rebuild" => Some("scope"),
        "session.get" => None,
        _ => Some("scopes"),
    };
    if settings.access.read_scopes.is_empty()
        && settings.access.write_scopes.is_empty()
        && !scope_field.is_some_and(|field| input.get(field).is_some())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Memnive is not enabled in this directory. Run memnive init in this directory.",
        ));
    }
    let hello = scoped_hello("cli", directory, settings, args.session.as_deref());
    let mut client = connect(hello).await?;
    let request = Uuid::now_v7().to_string();
    let reply = if let Some(budget) = export_budget {
        memnive::memory_export::request(&mut client, input, &request, budget).await?
    } else {
        client.request(&args.operation, input, &request).await?
    };
    worker_result(&reply, &request)
}

async fn capture_settings(
    home: &Path,
    host: Host,
    directory: &Path,
) -> io::Result<Option<DirectorySettings>> {
    match host {
        Host::Codex => directory_settings::read(
            directory,
            &memnive::process_environment::read()?,
            Duration::from_millis(1800),
        )
        .await
        .map(Some),
        Host::ClaudeCode | Host::Gemini | Host::Agy => {
            directory_settings::resolve_memnive(home, directory)
                .map(|resolved| resolved.map(|resolved| resolved.settings))
        }
    }
}

const HOOK_WORKER_TIMEOUT: Duration = Duration::from_secs(2);

fn persona_stage_error(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound | io::ErrorKind::InvalidInput => {
            "requested persona is unavailable or incomplete"
        }
        _ => "could not stage the persona turn",
    }
}

async fn persona_context(home: &Path, hello: Value, input: Value) -> Option<Value> {
    let mut client = super::cli_worker::connect_hello(home, hello).await.ok()?;
    let response = client
        .request("persona.context", input, &Uuid::now_v7().to_string())
        .await
        .ok()?;
    if response["error"]["data"]["code"] == "NOT_FOUND" {
        eprintln!("memnive hook: NOT_FOUND: requested persona is unavailable or incomplete");
    }
    if response["result"]["ok"] != true {
        return None;
    }
    Some(response["result"]["value"].clone())
}

struct HookProfile<'a> {
    host: Host,
    claude_project: Option<&'a str>,
    selection: PersonaSelection,
}

async fn capture_hook(
    home: &Path,
    profile: HookProfile<'_>,
    input: &Value,
    read_settings: impl AsyncFnOnce(&Path, Host, &Path) -> io::Result<Option<DirectorySettings>>,
    connect: impl AsyncFnOnce(&Path, Value) -> bool,
    query: impl AsyncFnOnce(&Path, Value, Value) -> Option<Value>,
) -> io::Result<HookResponse> {
    let HookProfile {
        host,
        claude_project,
        selection,
    } = profile;
    if host == Host::Agy
        && let Some(session) = input["conversationId"].as_str().filter(|id| !id.is_empty())
        && let Some(cwd) = input["cwd"].as_str()
        && Path::new(cwd).is_absolute()
        && let Ok(store) = Store::for_home(home)
    {
        let _ = store.record_session_directory(
            host.source(),
            session,
            cwd,
            chrono::Utc::now().timestamp_millis(),
        );
    }
    let (project, event) = match host {
        Host::Codex | Host::Agy => (input["cwd"].as_str(), hook::capture_event(host, input)),
        Host::Gemini => {
            let store = Store::for_home(home)?;
            let mut event = hook::gemini::normalize(&store, input);
            if matches!(event, Err(hook::Rejection::GeminiForgetMapUnavailable)) {
                tokio::time::sleep(Duration::from_millis(50)).await;
                event = hook::gemini::normalize(&store, input);
            }
            (input["cwd"].as_str(), event)
        }
        Host::ClaudeCode => (
            claude_project,
            memnive::claude_code_hook::normalize(input, claude_project),
        ),
    };
    let event = match event {
        Ok(Some(event)) => event,
        Ok(None) => return Ok(Default::default()),
        Err(rejection) => {
            use memnive::{capture::RejectionReason, hook::Rejection};
            // Forget applies even if capture has since been disabled.
            let (reason, forget) = match rejection {
                Rejection::GeminiForgetTurnMissing => {
                    (RejectionReason::GeminiForgetTurnMissing, true)
                }
                Rejection::GeminiForgetMapInvalid => {
                    (RejectionReason::GeminiForgetMapInvalid, true)
                }
                Rejection::GeminiForgetMapUnavailable => {
                    (RejectionReason::GeminiForgetMapUnavailable, true)
                }
                Rejection::MissingPromptId => (RejectionReason::MissingPromptId, false),
                Rejection::InvalidEvent => (RejectionReason::InvalidEvent, false),
                _ => return Ok(Default::default()),
            };
            let record = |store: Store| {
                store.record_rejection(host.source(), reason, chrono::Utc::now().timestamp_millis())
            };
            if forget {
                eprintln!(
                    "memnive hook: could not mark this Gemini turn for forgetting ({reason:?})."
                );
                let _ = Store::for_home(home).and_then(record);
            } else if let Some(project) = project.filter(|path| !path.is_empty())
                && let Ok(Some(settings)) = read_settings(home, host, Path::new(project)).await
                && let Some(name) = settings.access.capture_scope.as_deref()
                && let Ok(store) = Store::for_home(home)
                && store.allows_capture(name)
            {
                let _ = record(store);
            }
            return Ok(Default::default());
        }
    };
    let store = || Store::for_home(home);
    let source = host.source();
    let directory = Path::new(event.directory);
    let denied = DirectorySettings {
        connection: None,
        access: Default::default(),
    };
    // Contact lets the Worker drain the queue. The Hook does not report whether it answered.
    let wake_worker = async |hello: Value| {
        let _ = tokio::time::timeout(HOOK_WORKER_TIMEOUT, connect(home, hello)).await;
    };
    if matches!(event.kind, CaptureKind::Write) {
        let _ = store().and_then(|store| store.reset_nudge_prompts(source, event.session));
    }
    let (record, can_nudge) = match &event.kind {
        CaptureKind::Prompt(record) => (Some(record), event.direct_host.is_some()),
        CaptureKind::Forget(record) => (Some(record), false),
        CaptureKind::Write => return Ok(Default::default()),
        CaptureKind::Stop(record) => (record.as_ref(), false),
    };
    let destination = store().ok();
    let persona = destination
        .as_ref()
        .filter(|_| !matches!(event.kind, CaptureKind::Forget(_)))
        .map_or_default(|s| {
            s.stage_persona_with_selection(&event, &selection)
                .unwrap_or_else(|error| {
                    if matches!(selection, PersonaSelection::Explicit(_)) {
                        eprintln!("memnive hook: {}", persona_stage_error(error.kind()));
                    }
                    Action::None
                })
        });
    // A confirmed remote ticket already identifies the persona for this turn.
    let remote_stop = selection != PersonaSelection::Disabled
        && destination
            .as_ref()
            .is_some_and(|s| s.stage_remote_stop(&event).unwrap_or(false));
    let settings = if record.is_some() {
        read_settings(home, host, directory).await
    } else {
        Ok(None)
    };
    let enabled = settings
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .filter(|settings| settings.access.capture_scope.is_some());
    let deferred = host == Host::Codex
        && settings
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::Other);
    let enqueue = record
        .filter(|_| enabled.is_some() || deferred || matches!(event.kind, CaptureKind::Forget(_)));
    let hello = scoped_hello(
        "hook",
        directory,
        enabled.unwrap_or(&denied),
        Some(event.session),
    );
    // Start the context deadline after reading agent settings, but before
    // admission lets the work consumer send an unlinked original.
    let remote = destination.as_ref().and_then(|s| {
        s.begin_remote_prompt_with_selection(&event, &selection)
            .ok()
            .flatten()
    });
    let capture = match enqueue {
        Some(record) => store().and_then(|store| {
            store.enqueue_with_selection(
                host.permission_source(),
                (!deferred).then_some(&hello),
                record,
                event.direct_host.is_some(),
                &selection,
            )
        }),
        None if matches!(event.kind, CaptureKind::Stop(_)) => {
            store().and_then(|store| store.enqueue_stop_only(source, event.session, &event.turn))
        }
        None => Ok(json!({"status":"skipped"})),
    };
    if matches!(event.kind, CaptureKind::Forget(_)) {
        if capture.is_err() {
            eprintln!(
                "memnive hook: could not record the forget request. Retry forgetting this turn."
            );
        } else if capture
            .as_ref()
            .is_ok_and(|result| result["urgent"] != true)
        {
            // Avoid waiting a second time for a busy queue just to reset nudges.
            let _ = store().and_then(|store| store.reset_nudge_prompts(source, event.session));
        }
    }
    // Even a duplicate work marker can have a local persona request to drain.
    let wake_persona = remote_stop
        || matches!(persona, Action::Wake)
        || matches!(event.kind, CaptureKind::Forget(_))
            && destination
                .as_ref()
                .is_some_and(|s| s.has_persona_forgets().unwrap_or(false));
    if !wake_persona
        && let Ok(result) = &capture
        && result["forgotten"] == true
    {
        if result["status"] == "queued" {
            let hello = scoped_hello("hook", directory, &denied, Some(event.session));
            wake_worker(hello).await;
        }
        return Ok(Default::default());
    }
    let should_nudge = can_nudge
        && capture
            .as_ref()
            .is_ok_and(|result| result["status"] == "queued")
        && enabled
            .and_then(|s| s.access.write_scope.as_deref())
            .is_some_and(|scope| {
                store()
                    .and_then(|store| store.take_nudge(source, event.session, scope))
                    .unwrap_or(false)
            });
    let mut output = hook::CaptureOutput {
        nudge: should_nudge,
        context: None,
    };
    let mut confirmation = None;
    let mut metrics = None;
    let local = match persona {
        Action::Context(request) => Some(request),
        _ => None,
    };
    let request = remote
        .as_ref()
        .map(|r| (r.input(), r.deadline))
        .or_else(|| {
            local.as_ref().map(|r| {
                (
                    json!({"turnKey": r.key}),
                    std::time::Instant::now() + hook::PERSONA_CONTEXT_TIMEOUT,
                )
            })
        });
    if let Some((input, deadline)) = request {
        let mut hello = scoped_hello("hook", directory, &denied, Some(event.session));
        if remote.is_none()
            && let Some(request) = &local
        {
            if request.wake_before_context {
                hello["client"]["adapterId"] = json!(memnive::capture::persona::WAKE_ADAPTER);
            }
            // Pin context to the signed prompt even if the home changes during admission.
            hello["personaSelection"] =
                json!(PersonaSelection::Explicit(request.persona_id.clone()));
        }
        // This hello already wakes the Worker, including when retrieval times out.
        let mut value = tokio::time::timeout_at(deadline.into(), query(home, hello, input))
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        // Never copy arbitrary Worker JSON into stderr. Only typed counters and flags survive.
        if let Some(raw) = value.get_mut("metrics") {
            metrics = serde_json::from_value(raw.take()).ok();
        }
        let text = value["context"].as_str().filter(|text| {
            !text.trim().is_empty()
                && text
                    .encode_utf16()
                    .nth(hook::persona_context_limit())
                    .is_none()
        });
        if let Some(request) = remote {
            if let Some(text) = text
                && let Some(ticket) = value["ticket"].as_str().and_then(|s| s.parse().ok())
                && std::time::Instant::now() < deadline
            {
                output.context = Some(text.into());
                confirmation = Some(Confirmation::Remote(request, ticket));
            } else if let Some(store) = destination {
                let _ = store.finish_remote_context(request, None);
            }
        } else if let (Some(request), Some(text)) = (local, text) {
            output.context = Some(text.into());
            confirmation = Some(Confirmation::Local(request));
        }
    } else if wake_persona
        || enqueue.is_some()
            && (!capture.as_ref().is_ok_and(|v| v["status"] == "skipped")
                || memnive::platform::PlatformPaths::for_home(home)
                    .and_then(|paths| memnive::WorkerSettings::read(&paths))
                    .is_ok_and(|settings| settings.is_some_and(|s| s.is_client()))
                    && store().and_then(|s| s.should_refresh()).unwrap_or(false))
    {
        let mut hello = hello;
        if wake_persona {
            hello["client"]["adapterId"] = json!(memnive::capture::persona::WAKE_ADAPTER);
        }
        wake_worker(hello).await;
    }
    Ok(HookResponse {
        output: output.json(host),
        stats: HookStats {
            nudge_units: if output.nudge {
                hook::NUDGE_MESSAGE.encode_utf16().count()
            } else {
                0
            },
            context_units: output
                .context
                .as_deref()
                .map_or(0, |s| s.encode_utf16().count()),
            metrics,
        },
        confirmation,
    })
}

fn scoped_hello(
    kind: &str,
    directory: &Path,
    settings: &DirectorySettings,
    session: Option<&str>,
) -> Value {
    let mut hello = json!({
        "protocolVersion": 1,
        "connectionKind": "scoped",
        "client": {
            "kind": kind,
            "adapterId": format!("personal:{}", settings.connection.as_deref().unwrap_or("directory"))
        },
        "projectPath": directory,
        "memoryAccess": settings.access,
    });
    if let Some(session) = session {
        hello["externalSessionId"] = json!(session);
    }
    hello
}
fn registered_hook(records: &[Value], adapter: &str, id: Option<&str>) -> bool {
    let Some(id) = id else {
        return false;
    };
    records.iter().any(|record| {
        record["integrationId"].as_str() == Some(id)
            && record["adapterId"] == adapter
            && record["components"]
                .as_array()
                .is_some_and(|components| components.iter().any(|component| component == "hook"))
    })
}
fn worker_result(reply: &Value, request: &str) -> io::Result<Value> {
    let result = if let Some(error) = reply.get("error") {
        let mut result = json!({"ok":false,"requestId":request,"error":{"code":error["data"]["code"].as_str().unwrap_or("INTERNAL"),"message":error["message"].as_str().unwrap_or("The command could not be completed."),"retryable":error["data"]["retryable"].as_bool().unwrap_or(false)}});
        if let Some(reason) = error["data"].get("reason") {
            result["error"]["reason"] = reason.clone();
            if result["error"]["code"] == "SCOPE_DENIED" && reason == "WORKING_DIRECTORY_UNVERIFIED"
            {
                result["error"]["message"] = json!(
                    "The working directory could not be verified. Run memnive init in the directory to use memories."
                );
            }
        }
        // Worker operations explain an error with values, not text: pass them on.
        if let Some(values) = error["data"]
            .get("values")
            .filter(|values| values.as_object().is_some_and(|values| !values.is_empty()))
        {
            result["error"]["values"] = values.clone();
        }
        result
    } else {
        reply
            .get("result")
            .cloned()
            .ok_or_else(|| io::Error::other("Invalid Worker response"))?
    };
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    use memnive::{keys::MemoryKeyStore, platform::directories::DirectoryStore};
    use memnive_protocol::access::MemoryAccess;

    include!("../tests/persona_delivery.rs");

    #[test]
    fn persona_hook_distinguishes_staging_failures_from_missing_personas() {
        for kind in [
            io::ErrorKind::WouldBlock,
            io::ErrorKind::TimedOut,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
        ] {
            assert_eq!(
                persona_stage_error(kind),
                "could not stage the persona turn"
            );
        }
    }

    async fn capture_hook(
        home: &Path,
        host: Host,
        claude_project: Option<&str>,
        input: &Value,
        read_settings: impl AsyncFnOnce(&Path, Host, &Path) -> io::Result<Option<DirectorySettings>>,
        connect: impl AsyncFnOnce(&Path, Value) -> bool,
        query: impl AsyncFnOnce(&Path, Value, Value) -> Option<Value>,
    ) -> io::Result<HookResponse> {
        super::capture_hook(
            home,
            HookProfile {
                host,
                claude_project,
                selection: PersonaSelection::Inherit,
            },
            input,
            read_settings,
            connect,
            query,
        )
        .await
    }

    fn capture_grant(enabled: bool) -> MemoryAccess {
        MemoryAccess {
            read_scopes: vec!["common".into(), "common-log".into()],
            write_scopes: vec!["common".into()],
            write_scope: Some("common".into()),
            capture_scope: enabled.then(|| "common-log".into()),
        }
    }

    fn hook_capture_settings(home: &Path, enabled: bool) {
        let access = capture_grant(enabled);
        let store = DirectoryStore::for_home(home).unwrap();
        let snapshot = store.snapshot().unwrap();
        store
            .upsert(snapshot.revision.as_deref(), home, true, &access)
            .unwrap();
    }

    fn hook_prompt(directory: &Path) -> Value {
        json!({
            "cwd":directory,"session_id":"session","transcript_path":null,
            "hook_event_name":"UserPromptSubmit","turn_id":"turn","prompt_id":"turn","prompt":"hello",
        })
    }

    #[tokio::test]
    async fn gemini_forget_diagnoses_unresolved_turns_without_content() {
        use memnive::capture::RejectionReason::*;
        let fixture = nudge_home().await;
        let home = fixture.path();
        let store = Store::for_home(home).unwrap();
        let host = Host::Gemini;
        let input = json!({"cwd":home, "session_id":"private-session", "hook_event_name":"BeforeTool",
            "tool_name":"mcp_memnive_memory_forget", "tool_input":"private content"});
        let directory = home.join(".memnive/capture");
        let path = directory.join("gemini-turns.v1.json");
        let check = async |reason| {
            assert_eq!(quiet_hook(home, host, &input).await, json!({}));
            assert_eq!(store.rejections(host.source()).unwrap()[&reason].count, 1);
        };
        check(GeminiForgetTurnMissing).await;
        let mut prompt = input.clone();
        prompt["hook_event_name"] = json!("BeforeAgent");
        prompt["prompt"] = json!("private content");
        hook::gemini::normalize(&store, &prompt).unwrap().unwrap();
        let mut signed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        signed["mac"] = json!("tampered");
        std::fs::write(&path, signed.to_string()).unwrap();
        check(GeminiForgetMapInvalid).await;
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        check(GeminiForgetMapUnavailable).await;
        // The map becomes readable between the first attempt and the retry.
        let (output, ()) = tokio::join!(biased;
            quiet_hook(home, host, &input),
            async { std::fs::remove_dir(&path).unwrap() }
        );
        assert_eq!(output, json!({}));
        let counts = store.rejections(host.source()).unwrap();
        assert_eq!(counts[&GeminiForgetMapUnavailable].count, 1);
        assert_eq!(counts[&GeminiForgetTurnMissing].count, 2);
        let records = std::fs::read_to_string(directory.join("rejections.json")).unwrap();
        assert!(!records.contains("private"));
        assert!(!records.contains(home.to_str().unwrap()));
    }

    #[tokio::test]
    async fn hosts_count_invalid_events_only_when_capture_is_enabled() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let store = Store::for_home(home).unwrap();
        let transcript = home.join("delegated.jsonl");
        std::fs::write(
            &transcript,
            r#"{"type":"session_meta","payload":{"originator":"Claude Code"}}"#,
        )
        .unwrap();
        for host in [Host::Codex, Host::ClaudeCode, Host::Agy] {
            let mut missing = hook_prompt(home);
            missing.as_object_mut().unwrap().remove("session_id");
            missing["prompt"] = json!("private rejection content");
            let mut malformed = hook_prompt(home);
            malformed["agent_id"] = json!(false);
            if host == Host::Agy {
                missing = agy_input(home, "PreInvocation");
                missing
                    .as_object_mut()
                    .unwrap()
                    .remove("rootConversationId");
                malformed = agy_input(home, "PreInvocation");
                malformed["invocationNum"] = json!(false);
            }
            for (enabled, expected_count) in [(false, 0), (true, 2)] {
                for input in [&missing, &malformed] {
                    let output = capture_json(
                        home,
                        host,
                        home.to_str(),
                        input,
                        async |_, actual_host, directory| {
                            assert_eq!(host, actual_host);
                            assert_eq!(directory, home);
                            Ok(Some(DirectorySettings {
                                connection: None,
                                access: capture_grant(enabled),
                            }))
                        },
                        unexpected_connect,
                    )
                    .await
                    .unwrap();
                    assert_eq!(output, json!({}));
                }
                let counts = store.rejections(host.source()).unwrap();
                if expected_count == 0 {
                    assert!(counts.is_empty());
                } else {
                    let invalid = &counts[&memnive::capture::RejectionReason::InvalidEvent];
                    assert_eq!(invalid.count, expected_count);
                    assert!(invalid.last_at > 0);
                }
            }
            let counts = store.rejections(host.source()).unwrap();
            let mut subagent = missing.clone();
            subagent["rootConversationId"] = json!("parent");
            subagent["agent_id"] = json!("child");
            assert_eq!(quiet_hook(home, host, &subagent).await, json!({}));
            subagent.as_object_mut().unwrap().remove("hook_event_name");
            assert_eq!(quiet_hook(home, host, &subagent).await, json!({}));
            if host == Host::Codex {
                missing["transcript_path"] = json!(transcript);
                assert_eq!(quiet_hook(home, host, &missing).await, json!({}));
                missing["hook_event_name"] = json!(false);
                assert_eq!(quiet_hook(home, host, &missing).await, json!({}));
            }
            assert_eq!(store.rejections(host.source()).unwrap(), counts);
        }
        let json = std::fs::read_to_string(home.join(".memnive/capture/rejections.json")).unwrap();
        assert!(!json.contains("private rejection content"));
    }

    #[tokio::test]
    async fn codex_queues_prompts_with_future_metadata_and_omitted_model() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let mut input = hook_prompt(home);
        input["permission_mode"] = json!("future-mode");
        input["extra_metadata"] = json!({"future":"value"});
        let output = capture_json(
            home,
            Host::Codex,
            None,
            &input,
            enabled_settings,
            async |_, _| false,
        )
        .await
        .unwrap();
        assert_eq!(output, json!({}));
        assert_eq!(pending_count(home), 1);
    }

    #[tokio::test]
    async fn codex_settings_read_errors_queue_the_event_and_wake_without_grants() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let environment = [("PATH".into(), home.display().to_string())].into();
        let result = capture_json(
            home,
            Host::Codex,
            None,
            &hook_prompt(home),
            async |_, _, directory| {
                directory_settings::read(directory, &environment, Duration::from_secs(1))
                    .await
                    .map(Some)
            },
            async |_, hello| {
                assert_eq!(hello["memoryAccess"], json!(MemoryAccess::default()));
                false
            },
        )
        .await
        .unwrap();
        assert_eq!(result, json!({}));
        assert_eq!(pending_count(home), 1);
    }

    #[tokio::test]
    async fn codex_invalid_settings_are_neither_queued_nor_reported() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        for config in [
            json!({"mcp_servers": []}),
            json!({"mcp_servers": {"memnive": {
                "command": "memnive", "args": ["serve", "--capture", "on"]
            }}}),
        ] {
            let result = capture_json(
                home,
                Host::Codex,
                None,
                &hook_prompt(home),
                async |_, _, _| {
                    directory_settings::parse(&json!({"config": config}), &Default::default())
                        .map(Some)
                },
                unexpected_connect,
            )
            .await
            .unwrap();
            assert_eq!(result, json!({}));
        }
        assert!(!home.join(".memnive/capture").exists());
    }

    #[tokio::test]
    async fn hook_without_a_record_does_not_connect() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let prompt = hook_prompt(home);
        hook_capture_settings(home, false);
        let expect_quiet = async |input: &Value| {
            let output = capture_json(
                home,
                Host::ClaudeCode,
                home.to_str(),
                input,
                capture_settings,
                async |_, _| panic!("unexpected Worker connection for {input}"),
            )
            .await
            .unwrap();
            assert_eq!(output, json!({}), "{input}");
        };
        expect_quiet(&prompt).await;

        hook_capture_settings(home, true);
        let mut subagent = prompt;
        subagent["agent_id"] = json!("child");
        expect_quiet(&subagent).await;
        let stop = json!({"cwd":home,"session_id":"session","transcript_path":null,"turn_id":"turn","prompt_id":"turn",
            "hook_event_name":"Stop","last_assistant_message":null,"stop_hook_active":false});
        expect_quiet(&stop).await;
        assert!(!home.join(".memnive/capture").exists());
    }

    #[tokio::test]
    async fn hook_connects_after_attempting_enqueue_and_does_not_report_admission_failure() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        hook_capture_settings(home, true);
        MemoryKeyStore::for_home(home)
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let pending = home.join(".memnive/capture/pending");
        assert!(!pending.exists());

        let mut connected = false;
        let output = capture_json(
            home,
            Host::ClaudeCode,
            home.to_str(),
            &hook_prompt(home),
            capture_settings,
            async |worker_home, hello| {
                assert_eq!(worker_home, home);
                assert_eq!(hello["client"]["kind"], "hook");
                assert_eq!(hello["externalSessionId"], "session");
                // Enqueue initializes the queue, then fails to read the missing policy.
                assert!(pending.is_dir());
                connected = true;
                true
            },
        )
        .await
        .unwrap();
        assert!(connected);
        assert_eq!(output, json!({}));
    }

    #[tokio::test]
    async fn invalid_persona_config_suppresses_context_but_preserves_work_capture() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        hook_capture_settings(home, true);
        let config = home.join(".memnive/config.json");
        std::fs::write(
            config,
            r#"{"schemaVersion":1,"revision":1,"personaId":"../invalid"}"#,
        )
        .unwrap();
        let output = capture_hook(
            home,
            Host::ClaudeCode,
            home.to_str(),
            &user_prompt(home, 1),
            capture_settings,
            async |_, _| true,
            async |_, _, _| panic!("unexpected persona context"),
        )
        .await
        .unwrap();
        assert_eq!(output.output, json!({}));
        assert!(!home.join(".memnive/capture/persona/pending").exists());
        assert_eq!(pending_count(home), 1);
    }

    #[tokio::test]
    async fn hook_does_not_report_or_connect_with_invalid_directory_settings() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        hook_capture_settings(home, true);
        std::fs::write(home.join(".memnive/directories.v1.json"), "{").unwrap();
        let output = capture_json(
            home,
            Host::ClaudeCode,
            home.to_str(),
            &hook_prompt(home),
            capture_settings,
            async |_, _| panic!("unexpected Worker connection with invalid settings"),
        )
        .await
        .unwrap();
        assert_eq!(output, json!({}));
        assert!(!home.join(".memnive/capture").exists());
    }

    #[tokio::test]
    async fn codex_nudges_after_two_seconds_without_a_worker_reply() {
        let host = Host::Codex;
        let fixture = nudge_home().await;
        let home = fixture.path();
        queue_prompts(home, host, 2).await;
        let start = tokio::time::Instant::now();
        let output = tokio::time::timeout(
            Duration::from_secs(3),
            capture_json(
                home,
                host,
                home.to_str(),
                &host_prompt(home, host, 3),
                enabled_settings,
                async |_, _| std::future::pending().await,
            ),
        )
        .await
        .expect("Hook must respond while the Worker hello is still pending")
        .unwrap();
        assert!(start.elapsed() >= Duration::from_secs(2));
        assert_eq!(output, prompt_nudge());
        assert_eq!(pending_count(home), 3);

        let stop = stop_event(home);
        let output = tokio::time::timeout(Duration::from_secs(1), run_capture(home, host, &stop))
            .await
            .expect("a ready Worker should return before the two-second deadline");
        assert_eq!(output, json!({}));
        assert_eq!(pending_count(home), 4);
    }

    async fn capture_json(
        home: &Path,
        host: Host,
        project: Option<&str>,
        input: &Value,
        settings: impl AsyncFnOnce(&Path, Host, &Path) -> io::Result<Option<DirectorySettings>>,
        connect: impl AsyncFnOnce(&Path, Value) -> bool,
    ) -> io::Result<Value> {
        capture_hook(
            home,
            host,
            project,
            input,
            settings,
            connect,
            // Unit tests use embedded Workers. Never launch the test executable.
            async |_, _, _| None,
        )
        .await
        .map(|response| response.output)
    }

    async fn nudge_home() -> tempfile::TempDir {
        let (home, worker, mut admin, log) = capture_home().await;
        admin_call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":log,"allowCapture":true}),
        )
        .await;
        worker.shutdown().await.unwrap();
        home
    }
    async fn admin_call(
        admin: &mut memnive::WorkerConnection,
        method: &str,
        params: Value,
    ) -> Value {
        let reply=admin.request(json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method,"params":params})).await.unwrap().value;
        assert!(reply.get("result").is_some(), "{reply}");
        reply["result"]["value"].clone()
    }
    async fn capture_home() -> (
        tempfile::TempDir,
        memnive::Worker,
        memnive::WorkerConnection,
        Value,
    ) {
        let home = tempfile::tempdir().unwrap();
        MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        // Let the embedded Worker publish a real signed policy, then leave the queue undrained.
        let worker = memnive::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        let mut admin = worker.connect().await.unwrap();
        admin_call(
            &mut admin,
            "system.hello",
            json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
        )
        .await;
        let main = admin_call(&mut admin, "admin.scope.create", json!({"name":"common"})).await;
        let log = admin_call(
            &mut admin,
            "admin.scope.create",
            json!({"logOf":main["scopeId"]}),
        )
        .await;
        admin_call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":log["scopeId"],"name":"common-log"}),
        )
        .await;
        std::fs::write(
            home.path().join("transcript.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"source\":\"cli\",\"originator\":\"Codex CLI\"}}\n",
        )
        .unwrap();
        (home, worker, admin, log["scopeId"].clone())
    }

    #[tokio::test]
    async fn off_log_throttles_wakes_only_on_a_registered_terminal() {
        let (fixture, worker, _, _) = capture_home().await;
        worker.shutdown().await.unwrap();
        let home = fixture.path();
        let paths = memnive::platform::PlatformPaths::for_home(home).unwrap();
        let registration = Uuid::now_v7();
        let settings=serde_json::from_value(json!({"schemaVersion":1,
            "upstream":{"host":"127.0.0.1","port":1,"registrationId":registration,"token":"a".repeat(64)}})).unwrap();
        let capture = paths.root.join("capture");
        std::fs::rename(
            capture.join("policy.json"),
            capture.join(format!("policy-{registration}.json")),
        )
        .unwrap();
        memnive::WorkerSettings::replace(&paths, Some(&settings)).unwrap();
        let mut wakes = 0;
        for turn in 1..=3 {
            capture_json(
                home,
                Host::ClaudeCode,
                home.to_str(),
                &user_prompt(home, turn),
                enabled_settings,
                async |_, _| {
                    wakes += 1;
                    true
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(wakes, 1);
        assert_eq!(pending_count(home), 0);
    }

    #[tokio::test]
    async fn off_log_neither_queues_nor_connects_until_the_next_prompt_after_enable() {
        let (fixture, worker, mut admin, log) = capture_home().await;
        let home = fixture.path();
        let host = Host::ClaudeCode;
        for turn in 1..=3 {
            let result = capture_json(
                home,
                host,
                home.to_str(),
                &user_prompt(home, turn),
                enabled_settings,
                unexpected_connect,
            )
            .await
            .unwrap();
            assert_eq!(result, json!({}));
        }
        assert_eq!(pending_count(home), 0);
        let mut invalid = hook_prompt(home);
        invalid.as_object_mut().unwrap().remove("session_id");
        capture_json(
            home,
            host,
            home.to_str(),
            &invalid,
            enabled_settings,
            unexpected_connect,
        )
        .await
        .unwrap();
        assert!(
            Store::for_home(home)
                .unwrap()
                .rejections(host.source())
                .unwrap()
                .is_empty()
        );
        admin_call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":log,"allowCapture":true}),
        )
        .await;
        worker.shutdown().await.unwrap();
        assert_eq!(
            run_capture(home, host, &user_prompt(home, 4)).await,
            json!({})
        );
        assert_eq!(pending_count(home), 1);
    }

    fn pending_count(home: &Path) -> usize {
        std::fs::read_dir(home.join(".memnive/capture/pending"))
            .unwrap()
            .count()
    }

    fn stop_event(home: &Path) -> Value {
        json!({"cwd":home,"session_id":"session","turn_id":"turn-3","prompt_id":"turn-3", "model":"test",
            "permission_mode":"default","transcript_path":home.join("transcript.jsonl"),
            "hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"answer"})
    }

    fn user_prompt(home: &Path, turn: usize) -> Value {
        let mut prompt = hook_prompt(home);
        prompt["turn_id"] = json!(format!("turn-{turn}"));
        prompt["prompt_id"] = prompt["turn_id"].clone();
        prompt["model"] = json!("test");
        prompt["permission_mode"] = json!("default");
        prompt["transcript_path"] = json!(home.join("transcript.jsonl"));
        prompt
    }

    async fn enabled_settings(
        _: &Path,
        _: Host,
        _: &Path,
    ) -> io::Result<Option<DirectorySettings>> {
        Ok(Some(DirectorySettings {
            connection: None,
            access: capture_grant(true),
        }))
    }

    async fn unexpected_settings(
        _: &Path,
        _: Host,
        _: &Path,
    ) -> io::Result<Option<DirectorySettings>> {
        panic!("unexpected directory settings read")
    }

    async fn unexpected_connect(_: &Path, _: Value) -> bool {
        panic!("unexpected Worker connection")
    }

    async fn run_capture(home: &Path, host: Host, input: &Value) -> Value {
        capture_json(
            home,
            host,
            home.to_str(),
            input,
            enabled_settings,
            async |_, _| true,
        )
        .await
        .unwrap()
    }

    async fn quiet_hook(home: &Path, host: Host, input: &Value) -> Value {
        capture_json(
            home,
            host,
            home.to_str(),
            input,
            unexpected_settings,
            unexpected_connect,
        )
        .await
        .unwrap()
    }

    fn agy_input(home: &Path, event: &str) -> Value {
        json!({"conversationId":"session","rootConversationId":"session","cwd":home,"transcriptPath":home.join("transcript.jsonl"),"hookEventName":event,"invocationNum":0})
    }

    #[tokio::test]
    async fn agy_hook_records_only_absolute_session_directories() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        MemoryKeyStore::for_home(home)
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let store = Store::for_home(home).unwrap();
        for event in ["PreInvocation", "PostToolUse", "Stop"] {
            let mut input = agy_input(home, event);
            input["conversationId"] = json!(event);
            input.as_object_mut().unwrap().remove("invocationNum");
            run_capture(home, Host::Agy, &input).await;
            assert_eq!(
                store
                    .session_directory("agy", event)
                    .unwrap()
                    .unwrap()
                    .directory,
                home.to_str().unwrap()
            );
        }
        for cwd in ["relative", ""] {
            let mut input = agy_input(home, "PreInvocation");
            input["cwd"] = json!(cwd);
            run_capture(home, Host::Agy, &input).await;
            assert_eq!(store.session_directory("agy", "session").unwrap(), None);
        }
    }

    fn agy_nudge() -> Value {
        json!({"injectSteps":[{"systemMessage":{"systemMessage":hook::NUDGE_MESSAGE}}]})
    }

    fn host_prompt(home: &Path, host: Host, turn: usize) -> Value {
        if host != Host::Agy {
            return user_prompt(home, turn);
        }
        std::fs::write(home.join("transcript_full.jsonl"), format!("{}\n", json!({"step_index":turn,"type":"USER_INPUT","source":"USER_EXPLICIT","content":"hello"}))).unwrap();
        agy_input(home, "PreInvocation")
    }

    async fn queue_prompts(home: &Path, host: Host, count: usize) {
        for turn in 1..=count {
            assert_eq!(
                run_capture(home, host, &host_prompt(home, host, turn)).await,
                json!({})
            );
        }
    }

    fn prompt_nudge() -> Value {
        json!({"hookSpecificOutput":{
            "hookEventName":"UserPromptSubmit","additionalContext":hook::NUDGE_MESSAGE
        }})
    }

    #[tokio::test]
    async fn hook_counts_the_nudge_only_when_emitted() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        for turn in 1..=3 {
            let response = capture_hook(
                home,
                Host::ClaudeCode,
                home.to_str(),
                &user_prompt(home, turn),
                enabled_settings,
                async |_, _| true,
                async |_, _, _| None,
            )
            .await
            .unwrap();
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            write_hook(&mut stdout, &mut stderr, &response.output, &response.stats).unwrap();
            let expected = if turn == 3 {
                hook::NUDGE_MESSAGE.encode_utf16().count()
            } else {
                0
            };
            assert_eq!(
                String::from_utf8(stderr).unwrap(),
                format!(
                    "memnive hook output: jsonBytes={} nudgeUnits={expected} contextUnits=0\n",
                    stdout.len() - 1
                )
            );
        }
    }

    #[tokio::test]
    async fn only_queued_human_prompts_count_toward_the_nudge() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let host = Host::ClaudeCode;
        queue_prompts(home, host, 1).await;
        let prompt = user_prompt(home, 2);
        let mut notification = prompt.clone();
        notification["prompt"] = json!("<task-notification>finished</task-notification>");
        assert_eq!(quiet_hook(home, host, &notification).await, json!({}));
        let policy = home.join(".memnive/capture/policy.json");
        let backup = policy.with_extension("bak");
        std::fs::rename(&policy, &backup).unwrap();
        assert_eq!(run_capture(home, host, &prompt).await, json!({}));
        std::fs::rename(backup, &policy).unwrap();

        assert_eq!(run_capture(home, host, &prompt).await, json!({}));
        assert_eq!(
            run_capture(home, host, &user_prompt(home, 3)).await,
            prompt_nudge()
        );
        assert_eq!(pending_count(home), 3);
    }

    #[tokio::test]
    async fn the_third_prompt_keeps_its_nudge_while_waiting_for_the_worker() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let host = Host::ClaudeCode;
        queue_prompts(home, host, 2).await;
        let output = capture_json(
            home,
            host,
            home.to_str(),
            &user_prompt(home, 3),
            enabled_settings,
            async |_, _| {
                assert_eq!(
                    run_capture(home, host, &user_prompt(home, 4)).await,
                    json!({})
                );
                true
            },
        )
        .await
        .unwrap();
        assert_eq!(output, prompt_nudge());
        assert_eq!(pending_count(home), 4);
    }

    #[tokio::test]
    async fn codex_nudges_only_on_a_queued_direct_prompt_with_a_write_scope() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let host = Host::Codex;
        let delegated = home.join("delegated.jsonl");
        std::fs::write(
            &delegated,
            r#"{"type":"session_meta","payload":{"originator":"Claude Code"}}"#,
        )
        .unwrap();
        for (turn, transcript) in [
            (1, Value::Null),
            (2, json!("")),
            (3, json!(home.join("missing"))),
            (4, json!(delegated)),
        ] {
            let mut prompt = user_prompt(home, turn);
            prompt["transcript_path"] = transcript;
            assert_eq!(run_capture(home, host, &prompt).await, json!({}));
        }
        assert_eq!(pending_count(home), 3);

        // Even with a nudge due, a Stop only captures the answer.
        let mut stop = stop_event(home);
        assert_eq!(run_capture(home, host, &stop).await, json!({}));
        assert_eq!(pending_count(home), 4);
        stop["last_assistant_message"] = Value::Null;
        assert_eq!(quiet_hook(home, host, &stop).await, json!({}));

        let prompt = user_prompt(home, 5);
        let output = capture_json(
            home,
            host,
            home.to_str(),
            &prompt,
            async |_, _, _| {
                let mut access = capture_grant(true);
                access.capture_scope = Some("absent-log".into());
                access.read_scopes.push("absent-log".into());
                Ok(Some(DirectorySettings {
                    connection: None,
                    access,
                }))
            },
            async |_, _| true,
        )
        .await
        .unwrap();
        assert_eq!(output, json!({}));
        assert_eq!(pending_count(home), 4);

        let output = capture_json(
            home,
            host,
            home.to_str(),
            &prompt,
            async |_, _, _| {
                let mut access = capture_grant(true);
                access.write_scope = None;
                access.write_scopes.clear();
                Ok(Some(DirectorySettings {
                    connection: None,
                    access,
                }))
            },
            async |_, _| true,
        )
        .await
        .unwrap();
        assert_eq!(output, json!({}));
        assert_eq!(pending_count(home), 5);
        assert_eq!(
            run_capture(home, host, &user_prompt(home, 6)).await,
            prompt_nudge()
        );
        assert_eq!(
            run_capture(home, host, &user_prompt(home, 7)).await,
            json!({})
        );
    }

    #[tokio::test]
    async fn successful_write_and_both_forget_events_reset_the_count() {
        for host in [Host::ClaudeCode, Host::Agy] {
            for (event, tool) in [
                ("PostToolUse", "mcp__memnive__memory_write"),
                ("PostToolUse", "mcp__memnive__memory_forget"),
                ("PostToolUseFailure", "mcp__memnive__memory_forget"),
                ("PostToolUse", "mcp__psynive__forget_search"),
                ("PostToolUseFailure", "mcp__psynive__forget"),
            ] {
                let fixture = nudge_home().await;
                let home = fixture.path();
                queue_prompts(home, host, 2).await;
                let mut input = user_prompt(home, 2);
                input["hook_event_name"] = json!(event);
                input["tool_name"] = json!(tool);
                if host == Host::Agy {
                    input = agy_input(home, "PostToolUse");
                    let (server, name) = tool
                        .strip_prefix("mcp__")
                        .unwrap()
                        .split_once("__")
                        .unwrap();
                    input["toolCall"] = json!({"name":"call_mcp_tool","args":{"ServerName":server,"ToolName":name}});
                    input["error"] = json!(if event == "PostToolUseFailure" {
                        "failed"
                    } else {
                        ""
                    });
                }
                if tool == "mcp__memnive__memory_write" {
                    assert_eq!(quiet_hook(home, host, &input).await, json!({}));
                } else {
                    assert_eq!(run_capture(home, host, &input).await, json!({}));
                }
                for turn in [3, 4] {
                    assert_eq!(
                        run_capture(home, host, &host_prompt(home, host, turn)).await,
                        json!({})
                    );
                }
                assert_eq!(
                    run_capture(home, host, &host_prompt(home, host, 5)).await,
                    if host == Host::Agy {
                        agy_nudge()
                    } else {
                        prompt_nudge()
                    }
                );
            }
        }
    }

    #[tokio::test]
    async fn failed_write_leaves_the_nudge_count_intact() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let host = Host::ClaudeCode;
        queue_prompts(home, host, 2).await;
        let mut failure = user_prompt(home, 2);
        failure["hook_event_name"] = json!("PostToolUseFailure");
        failure["tool_name"] = json!("mcp__memnive__memory_write");
        assert_eq!(quiet_hook(home, host, &failure).await, json!({}));
        assert_eq!(
            run_capture(home, host, &user_prompt(home, 3)).await,
            prompt_nudge()
        );
    }

    #[tokio::test]
    async fn forgotten_prompts_and_stops_leave_no_body_pending_even_after_capture_is_disabled() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let host = Host::ClaudeCode;
        let mut marker = user_prompt(home, 3);
        marker["hook_event_name"] = json!("PostToolUse");
        marker["tool_name"] = json!("mcp__memnive__memory_forget");
        assert_eq!(run_capture(home, host, &marker).await, json!({}));
        let prompt = capture_json(
            home,
            host,
            home.to_str(),
            &user_prompt(home, 3),
            enabled_settings,
            unexpected_connect,
        )
        .await
        .unwrap();
        assert_eq!(prompt, json!({}));
        for (enabled, message) in [
            (true, Some("answer")),
            (false, Some("answer")),
            (true, None),
        ] {
            let mut input = stop_event(home);
            input["last_assistant_message"] = json!(message);
            let stop = capture_json(
                home,
                host,
                home.to_str(),
                &input,
                async |_, _, _| {
                    Ok(Some(DirectorySettings {
                        connection: None,
                        access: capture_grant(enabled),
                    }))
                },
                async |_, hello| {
                    assert_eq!(hello["memoryAccess"], json!(MemoryAccess::default()));
                    false
                },
            )
            .await
            .unwrap();
            assert_eq!(stop, json!({}));
        }
        assert_eq!(pending_count(home), 0);
    }

    async fn select_mira(admin: &mut memnive::WorkerConnection) {
        let preview = admin_call(
            admin,
            "admin.persona.select",
            json!({"personaId":"mira","dryRun":true}),
        )
        .await;
        admin_call(
            admin, "admin.persona.select",
            json!({"personaId":"mira","dryRun":false, "expectedConfigRevision":preview["configRevision"]}),
        ).await;
    }

    async fn persona_home() -> (
        tempfile::TempDir,
        memnive::Worker,
        memnive::WorkerConnection,
    ) {
        let (temp, worker, mut admin, _) = capture_home().await;
        let seed = json!({"name":"mira","profile":"test","beliefs":[]});
        admin_call(
            &mut admin,
            "admin.persona.create",
            json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false}),
        )
        .await;
        select_mira(&mut admin).await;
        (temp, worker, admin)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn relay_hook_selection_controls_admission_before_the_worker_is_contacted() {
        for (selected, selection, expected) in [
            (false, PersonaSelection::Explicit("yuki".into()), true),
            (true, PersonaSelection::Disabled, false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            cached_persona_policy(home, selected);
            let mut queried = false;
            for input in [
                host_prompt(home, Host::ClaudeCode, 1),
                host_stop(home, Host::ClaudeCode, 1),
            ] {
                let response = super::capture_hook(
                    home,
                    HookProfile {
                        host: Host::ClaudeCode,
                        claude_project: home.to_str(),
                        selection: selection.clone(),
                    },
                    &input,
                    async |_, _, _| Ok(None),
                    async |_, _| {
                        assert!(expected);
                        true
                    },
                    async |_, _, input| {
                        assert!(!queried);
                        queried = true;
                        assert!(input["remote"]["attempt"].is_string());
                        Some(json!({"context":"server","ticket":Uuid::new_v4()}))
                    },
                )
                .await
                .unwrap();
                response.write_to(home, io::sink()).unwrap();
            }
            assert_eq!(queried, expected);
            assert_eq!(
                Store::for_home(home).unwrap().pending().unwrap().captures,
                u64::from(expected)
            );
        }
    }

    #[tokio::test]
    async fn legacy_codex_only_uninit_blocks_persona_staging_but_allows_enabled_children() {
        use memnive::{host_setup::MemorySettings, platform::directories::CodexDirectoryStore};
        let (temp, worker, _admin) = persona_home().await;
        let home = temp.path();
        let parent = memnive::host_setup::directory(home).unwrap();
        let child = parent.join("child");
        std::fs::create_dir(&child).unwrap();
        let registered = CodexDirectoryStore::for_home(home).unwrap();
        for (path, enabled) in [(&parent, false), (&child, true)] {
            registered.record(path).unwrap();
            MemorySettings::prepare(path)
                .unwrap()
                .write(enabled, &Default::default())
                .unwrap();
        }
        let prompt = async |cwd: &Path, turn| {
            let mut event = user_prompt(home, turn);
            event["cwd"] = json!(cwd);
            capture_hook(
                home,
                Host::Codex,
                None,
                &event,
                async |_, _, _| Ok(None),
                unexpected_connect,
                async |_, _, _| Some(json!({"context":"context"})),
            )
            .await
            .unwrap()
            .output
        };
        assert_eq!(prompt(&parent, 1).await, json!({}));
        assert!(!home.join(".memnive/capture/persona/pending").exists());
        assert_eq!(
            prompt(&child, 2).await["hookSpecificOutput"]["additionalContext"],
            "context"
        );
        let file = parent.join(".codex/config.toml");
        std::fs::write(
            &file,
            "[mcp_servers.memnive]\ncommand = \"memnive\"\nenabled = true\nargs = [\"serve\"]",
        )
        .unwrap();
        assert_eq!(prompt(&parent, 3).await, json!({}));
        std::fs::remove_file(file).unwrap();
        assert_eq!(prompt(&parent, 4).await, json!({}));
        assert!(!home.join(".memnive/directories.v1.json").exists());
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_explicit_prompt_is_bound_through_context_stop_and_recovery() {
        let (temp, worker, mut admin, _) = capture_home().await;
        let home = temp.path();
        for id in ["mira", "yuki"] {
            let seed = json!({"name":id,"profile":format!("Guide {id}"),"beliefs":[]});
            admin_call(
                &mut admin,
                "admin.persona.create",
                json!({"personaId":id,"seedJson":seed.to_string(),"dryRun":false}),
            )
            .await;
        }
        let run = async |id: &str, input: Value| {
            super::capture_hook(
                home,
                HookProfile {
                    host: Host::ClaudeCode,
                    claude_project: home.to_str(),
                    selection: PersonaSelection::Explicit(id.into()),
                },
                &input,
                async |_, _, _| Ok(None),
                async |_, _| false,
                async |_, hello, key| {
                    assert_eq!(
                        hello["personaSelection"],
                        json!(PersonaSelection::Explicit("yuki".into()))
                    );
                    let mut peer = worker.connect().await.unwrap();
                    admin_call(&mut peer, "system.hello", hello).await;
                    Some(admin_call(&mut peer, "persona.context", key).await)
                },
            )
            .await
            .unwrap()
        };
        let mut forget = user_prompt(home, 1);
        forget["hook_event_name"] = json!("PostToolUse");
        forget["tool_name"] = json!("mcp__memnive__memory_forget");
        run("yuki", forget).await;
        assert_eq!(run("yuki", user_prompt(home, 1)).await.output, json!({}));
        let response = run("yuki", user_prompt(home, 3)).await;
        assert!(
            response.output.to_string().contains("Guide yuki"),
            "{}",
            response.output
        );
        response.write_to(home, io::sink()).unwrap();
        select_mira(&mut admin).await;
        run("mira", stop_event(home)).await;
        worker.shutdown().await.unwrap();
        let worker = memnive::Worker::start_initialized(home, None)
            .await
            .unwrap();
        let mut peer = worker.connect().await.unwrap();
        let hello = json!({
            "protocolVersion":1, "connectionKind":"scoped",
            "client":{"kind":"mcp","adapterId":"personal:directory"},
            "projectPath":home, "externalSessionId":"session",
            "personaSelection":PersonaSelection::Explicit("yuki".into())
        });
        admin_call(&mut peer, "system.hello", hello).await;
        let session = admin_call(&mut peer, "session.get", json!({})).await;
        let notes = &session["writeScopes"][0]["id"];
        let conversation = &session["personaConversation"]["id"];
        admin_call(
            &mut peer,
            "memory.remember",
            json!({"scope":notes,"body":"Orchid preference"}),
        )
        .await;
        for (scope, word) in [(notes, "Orchid"), (conversation, "answer")] {
            let result = admin_call(
                &mut peer,
                "memory.find",
                json!({"scopes":[scope],"words":word}),
            )
            .await;
            assert!(result.to_string().contains(word), "{result}");
        }
        worker.shutdown().await.unwrap();
        let db =
            rusqlite::Connection::open(home.join(".memnive/personas/yuki/persona.db")).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM shared_turn WHERE context_supplied = 1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn selected_persona_quotes_imported_background_in_hook_response() {
        let (temp, worker, mut admin, _) = capture_home().await;
        let home = temp.path();
        admin_call(
            &mut admin,
            "admin.persona.create",
            json!({
                "personaId":"mira", "dryRun":false,
                "seedJson": json!({"name":"mira","profile":"test","beliefs":[]}).to_string(),
                "backgroundsJson": json!([{"text":"Orion star atlas"}]).to_string()
            }),
        )
        .await;
        select_mira(&mut admin).await;
        for host in [Host::ClaudeCode, Host::Gemini] {
            let mut prompt = user_prompt(home, 1);
            if host == Host::Gemini {
                prompt = json!({"hook_event_name":"BeforeAgent","session_id":"gemini-session","cwd":home,
                "transcript_path":home.join("missing.json"),"timestamp":"2026-12-23T00:00:00Z"});
            }
            prompt["prompt"] = json!("Orion");
            let response = capture_hook(
                home,
                host,
                home.to_str(),
                &prompt,
                async |_, _, _| Ok(None),
                unexpected_connect,
                async |_, hello, key| {
                    let mut peer = worker.connect().await.unwrap();
                    admin_call(&mut peer, "system.hello", hello).await;
                    let mut value = admin_call(&mut peer, "persona.context", key).await;
                    value["metrics"]["sections"]["background"]["body"] =
                        json!("never log unknown fields");
                    Some(value)
                },
            )
            .await
            .unwrap();
            assert!(
                response.output["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap()
                    .contains("Orion star atlas")
            );
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            write_hook(&mut stdout, &mut stderr, &response.output, &response.stats).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&stdout).unwrap(),
                response.output
            );
            assert!(!response.output.to_string().contains("metrics"));
            let stderr = String::from_utf8(stderr).unwrap();
            assert_eq!(stderr.lines().count(), 1);
            assert!(!stderr.contains("Orion") && !stderr.contains("never log"));
            let (line, metrics) = stderr.trim_end().split_once(" metrics=").unwrap();
            let metrics: Value = serde_json::from_str(metrics).unwrap();
            assert_eq!(metrics["sections"]["background"]["included"], 1);
            assert_eq!(
                line,
                format!(
                    "memnive hook output: jsonBytes={} nudgeUnits=0 contextUnits={}",
                    stdout.len() - 1,
                    metrics["totalUnits"]
                )
            );
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_forget_wakes_the_running_worker_for_saved_and_started_turns() {
        for host in PERSONA_HOSTS {
            for interrupted in [false, true] {
                check_persona_forget(host, interrupted).await;
            }
        }
    }

    async fn check_persona_forget(host: Host, interrupted: bool) {
        let (temp, worker, mut admin) = persona_home().await;
        let home = temp.path();
        let db =
            rusqlite::Connection::open(home.join(".memnive/personas/mira/persona.db")).unwrap();
        let traces = || {
            db.query_row("SELECT count(*) FROM experience_trace", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        if interrupted {
            db.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON shared_turn BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        }
        let hook = async |input: Value| {
            capture_json(
                home,
                host,
                home.to_str(),
                &input,
                async |_, _, _| Ok(None),
                async |_, hello| {
                    assert_eq!(
                        hello["client"]["adapterId"],
                        memnive::capture::persona::WAKE_ADAPTER
                    );
                    let mut peer = worker.connect().await.unwrap();
                    admin_call(&mut peer, "system.hello", hello).await;
                    true
                },
            )
            .await
            .unwrap()
        };
        hook(host_prompt(home, host, 3)).await;
        hook(host_stop(home, host, 3)).await;
        if host == Host::Agy {
            let path = home.join("transcript_full.jsonl");
            let original = std::fs::read(&path).unwrap();
            seal_agy_reply(home, &worker).await;
            // Forget targets the original turn after the conversation rewinds.
            std::fs::write(path, original).unwrap();
        }
        // The Worker answers hello before draining. Wait for its next command.
        admin_call(&mut admin, "admin.scope.list", json!({})).await;
        let pending = home.join(".memnive/capture/persona/pending");
        if interrupted {
            let path = std::fs::read_dir(&pending)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let signed: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(signed["payload"]["started"], true);
            db.execute_batch("DROP TRIGGER interrupt").unwrap();
        } else {
            assert_eq!(traces(), 1);
        }
        let forget = if host == Host::Agy {
            let mut event = agy_input(home, "PostToolUse");
            event["toolCall"] = json!({"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}});
            event
        } else {
            json!({"session_id":"session","prompt_id":"turn-3","turn_id":"turn-3",
                "cwd":home,"transcript_path":home.join("transcript.jsonl"),
                "hook_event_name":"PostToolUse","tool_name":"mcp__memnive__memory_forget",
                "tool_use_id":"request","tool_input":{},"tool_response":"done"})
        };
        if interrupted {
            // A retry must wake even when the work marker already exists.
            capture_json(
                home,
                host,
                home.to_str(),
                &forget,
                async |_, _, _| Ok(None),
                async |_, _| false,
            )
            .await
            .unwrap();
            assert_eq!(Store::for_home(home).unwrap().pending_forgets().unwrap(), 1);
        }
        assert_eq!(hook(forget).await, json!({}));
        admin_call(&mut admin, "admin.scope.list", json!({})).await;
        assert_eq!(Store::for_home(home).unwrap().pending_forgets().unwrap(), 0);
        assert_eq!(std::fs::read_dir(&pending).unwrap().count(), 0);
        assert_eq!(traces(), 0);
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_stop_retries_a_missed_wake_on_a_running_worker() {
        let (temp, worker, _admin) = persona_home().await;
        let home = temp.path();
        let other = home.join("other");
        std::fs::create_dir(&other).unwrap();
        for (i, folder) in [(2, home), (3, other.as_path())] {
            capture_json(
                home,
                Host::ClaudeCode,
                folder.to_str(),
                &user_prompt(folder, i),
                capture_settings,
                unexpected_connect,
            )
            .await
            .unwrap();
            let mut stop = stop_event(folder);
            stop["prompt_id"] = json!(format!("turn-{i}"));
            capture_json(
                home,
                Host::ClaudeCode,
                folder.to_str(),
                &stop,
                capture_settings,
                async |_, hello| {
                    if i == 2 {
                        return false;
                    }
                    let mut peer = worker.connect().await.unwrap();
                    admin_call(&mut peer, "system.hello", hello).await;
                    true
                },
            )
            .await
            .unwrap();
        }
        worker.shutdown().await.unwrap();
        let queue = home.join(".memnive/capture/persona");
        assert_eq!(std::fs::read_dir(queue.join("pending")).unwrap().count(), 0);
        let receipts = std::fs::read_dir(queue.join("receipts")).unwrap();
        let mut committed = 0;
        for receipt in receipts {
            let bytes = std::fs::read(receipt.unwrap().path()).unwrap();
            let signed: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(signed["payload"]["outcome"], "committed");
            committed += 1;
        }
        assert_eq!(committed, 2);
    }

    #[tokio::test]
    async fn psynive_tool_forgetting_needs_no_config() {
        let fixture = nudge_home().await;
        let home = fixture.path();
        let mut tool = user_prompt(home, 3);
        tool["hook_event_name"] = json!("PostToolUse");
        tool["tool_name"] = json!("mcp__psynive__forget_search");
        run_capture(home, Host::Codex, &tool).await;
        run_capture(home, Host::Codex, &stop_event(home)).await;
        assert_eq!(pending_count(home), 0);
    }

    #[tokio::test]
    async fn memory_call_checks_directory_access_before_connecting() {
        let settings = DirectorySettings {
            connection: None,
            access: MemoryAccess::default(),
        };
        let id = "01900000-0000-4000-8000-000000000001";
        for (operation, input, should_connect) in [
            ("memory.search", json!({"query":"example"}), false),
            (
                "memory.search",
                json!({"query":"example","scope":{"kinds":["memory"]}}),
                false,
            ),
            ("session.get", json!({}), false),
            ("memory.export", json!({"ids":[id]}), false),
            (
                "memory.search",
                json!({"query":"example","scopes":[id]}),
                true,
            ),
            (
                "memory.remember",
                json!({"body":"example","scope":id}),
                true,
            ),
            ("memory.forget", json!({"mode":"preview","scope":id}), true),
            ("topic.rebuild", json!({"scope":id}), true),
        ] {
            let mut connected = false;
            let args = MemoryCall {
                operation: operation.into(),
                session: None,
                input: None,
            };
            let error = call_with_settings(
                &args,
                input,
                None,
                Path::new("."),
                &settings,
                async |hello| {
                    connected = true;
                    assert_eq!(hello["memoryAccess"], json!(settings.access));
                    Err(io::Error::other("Worker reached"))
                },
            )
            .await
            .unwrap_err();
            assert_eq!(connected, should_connect, "{operation}");
            if !connected {
                assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
                assert!(
                    error
                        .to_string()
                        .contains("Run memnive init in this directory.")
                );
            }
        }
    }

    #[test]
    fn directory_reason_restores_cli_guidance() {
        let reply = json!({"error":{"message":"The working directory could not be verified.","data":{"code":"SCOPE_DENIED","reason":"WORKING_DIRECTORY_UNVERIFIED","retryable":false}}});
        let result = worker_result(&reply, "request").unwrap();
        assert_eq!(
            result["error"]["message"],
            "The working directory could not be verified. Run memnive init in the directory to use memories."
        );
        assert_eq!(result["error"]["reason"], "WORKING_DIRECTORY_UNVERIFIED");
    }

    #[test]
    fn claude_connection_requires_registered_id_and_hook_component() {
        let record = json!({"integrationId":"registered","adapterId":"claude-code","adapterVersion":"2.0.0","components":["hook"]});
        assert!(registered_hook(
            std::slice::from_ref(&record),
            "claude-code",
            Some("registered")
        ));
        assert!(!registered_hook(
            std::slice::from_ref(&record),
            "claude-code",
            None
        ));
        assert!(!registered_hook(
            std::slice::from_ref(&record),
            "claude-code",
            Some("unknown")
        ));
        assert!(!registered_hook(&[], "claude-code", Some("registered")));
        for (field, value) in [
            ("adapterId", json!("codex")),
            ("components", json!(["mcp"])),
            ("components", Value::Null),
        ] {
            let mut wrong = record.clone();
            wrong[field] = value;
            assert!(!registered_hook(
                &[wrong],
                "claude-code",
                Some("registered")
            ));
        }
    }
}
