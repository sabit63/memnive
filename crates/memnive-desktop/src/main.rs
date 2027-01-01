//! Tauri host for the bundled Dashboard. Routes page requests through the
//! shared Worker client and provides native file dialogs. Cancellable reads
//! stop waiting on a matching cancellation ID, page change or timeout.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use memnive::{
    dashboard_client::{
        BODY_LIMIT, Endpoint, Failure, REQUEST_LIMIT, Route, SystemConnection, abandonable,
        admin_timeout, can_replay, session,
    },
    platform::PlatformPaths,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{Manager, webview::PageLoadEvent};
use tauri_plugin_dialog::DialogExt;
use tokio::{
    sync::{Semaphore, watch},
    time::timeout,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The window's title while its close waits for the protected writes.
const WAITING_TITLE: &str = "Memnive — Finishing a write…";

#[derive(Default)]
struct Cancellations {
    running: HashMap<String, watch::Sender<bool>>,
    // Native commands can arrive out of order. Bound late or unmatched IDs too.
    early: VecDeque<String>,
}

struct DesktopState {
    client: SystemConnection,
    requests: Semaphore,
    page_generation: watch::Sender<u64>,
    cancels: Mutex<Cancellations>,
    /// How many writes that must not be left half done are running.
    protected_writes: watch::Sender<usize>,
    /// Whether an exit already waits for those writes.
    exiting: AtomicBool,
    /// Whether a close of the window already waits for them.
    closing: AtomicBool,
}

/// Counts one protected write until its request ends.
struct ProtectedWrite<'a>(&'a watch::Sender<usize>);
impl Drop for ProtectedWrite<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

fn error(status: u16, message: &'static str) -> Value {
    failed(&Failure::new(status, message))
}
fn failed(failure: &Failure) -> Value {
    json!({"status":failure.status,"body":failure.body()})
}
fn reply(body: &Value) -> Value {
    json!({"status":200,"body":body})
}
impl DesktopState {
    fn new(paths: PlatformPaths, executable: PathBuf) -> Self {
        Self {
            client: SystemConnection::new(paths, executable),
            requests: Semaphore::new(REQUEST_LIMIT),
            page_generation: watch::Sender::new(0),
            cancels: Mutex::default(),
            protected_writes: watch::Sender::new(0),
            exiting: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        }
    }
    fn protect_write(&self) -> ProtectedWrite<'_> {
        self.protected_writes.send_modify(|count| *count += 1);
        ProtectedWrite(&self.protected_writes)
    }
    /// Waits for the protected writes, leaving the page's other requests alone.
    async fn protected_writes_done(&self) {
        let mut writes = self.protected_writes.subscribe();
        let _ = writes.wait_for(|count| *count == 0).await;
    }
    /// Before an exit, gives up what the Worker has not been sent and waits
    /// for the protected writes that it has.
    async fn finish_protected_writes(&self) {
        self.page_generation
            .send_modify(|generation| *generation += 1);
        self.protected_writes_done().await;
    }
    fn cancel(&self, id: &str) {
        let mut cancels = self.cancels.lock().unwrap();
        if let Some(cancelled) = cancels.running.get(id) {
            cancelled.send_replace(true);
        } else if !cancels.early.iter().any(|early| early == id) {
            if cancels.early.len() == REQUEST_LIMIT {
                cancels.early.pop_front();
            }
            cancels.early.push_back(id.to_owned());
        }
    }

    async fn cancellable<T>(
        &self,
        cancel: Option<&str>,
        request: impl Future<Output = T>,
    ) -> Option<T> {
        let mut page = self.page_generation.subscribe();
        let mut cancelled = cancel.map(|id| {
            let mut cancels = self.cancels.lock().unwrap();
            let early = cancels
                .early
                .iter()
                .position(|early| early == id)
                .and_then(|index| cancels.early.remove(index));
            let (sender, receiver) = watch::channel(early.is_some());
            cancels.running.insert(id.to_owned(), sender);
            receiver
        });
        let abandoned = async {
            match &mut cancelled {
                Some(cancelled) => {
                    let _ = cancelled.wait_for(|cancelled| *cancelled).await;
                }
                None => std::future::pending().await,
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = page.changed() => None,
            () = abandoned => None,
            result = request => Some(result),
        };
        if let Some(id) = cancel {
            self.cancels.lock().unwrap().running.remove(id);
        }
        outcome
    }

    async fn cancellable_write<T>(
        &self,
        cancel: Option<&str>,
        sent: &AtomicBool,
        request: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::pin!(request);
        match self.cancellable(cancel, request.as_mut()).await {
            // Resume the same exchange with its original deadline.
            None if sent.load(Ordering::Acquire) => Some(request.await),
            outcome => outcome,
        }
    }

    async fn cancellable_read<T>(
        &self,
        cancel: Option<&str>,
        request: impl Future<Output = T>,
    ) -> Option<Result<T, tokio::time::error::Elapsed>> {
        self.cancellable(cancel, async {
            let _guard = self.client.wait_for_switch().await;
            timeout(REQUEST_TIMEOUT, request).await
        })
        .await
    }

    #[cfg(test)]
    async fn request(&self, path: &str, method: &str, body: Value, cancel: Option<&str>) -> Value {
        self.dispatch(
            &self.client.destination().unwrap(),
            path,
            method,
            body,
            cancel,
        )
        .await
    }

    async fn dispatch(
        &self,
        destination: &str,
        path: &str,
        method: &str,
        body: Value,
        cancel: Option<&str>,
    ) -> Value {
        // Native commands accept only Dashboard endpoints and shared envelopes.
        // Scope binding, operation inputs and preview revisions stay in Worker.
        let Some(endpoint) = Endpoint::parse(method, path) else {
            return error(404, "Dashboard endpoint not found");
        };
        if body.to_string().len() > BODY_LIMIT {
            return error(413, "Request is too large");
        }
        let Some(route) = endpoint.validate(&body) else {
            return error(400, "Invalid Dashboard request");
        };
        // Remote control must remain reachable while Worker requests wait for a switch.
        let _permit = if matches!(route, Route::Remote(_)) {
            None
        } else {
            let Ok(permit) = self.requests.try_acquire() else {
                return error(429, "Dashboard is busy");
            };
            Some(permit)
        };
        let client = &self.client;
        let outcome = match route {
            Route::Session => {
                return match session("native-dashboard", Some(client)) {
                    Ok(body) => reply(&body),
                    Err(error) => failed(&error),
                };
            }
            Route::Remote(body) => {
                return match client.remote(body, ()).await {
                    Ok(body) => reply(&body),
                    Err(error) => failed(&error),
                };
            }
            Route::Heartbeat => {
                let request = async {
                    let current = client.destination()?;
                    client.request(&current, "system.status", json!({})).await
                };
                return match self.cancellable_read(cancel, request).await {
                    None => error(499, "Request cancelled"),
                    Some(Ok(Ok(_))) => json!({"status":204}),
                    Some(Ok(Err(failure))) => failed(&failure),
                    Some(Err(_)) => {
                        error(504, "Worker connection timed out. Refresh to reconnect.")
                    }
                };
            }
            Route::RemoveStage(id) => {
                return match client.remove_stage(id) {
                    Ok(()) => reply(&json!({"schemaVersion":1})),
                    Err(failure) => failed(&failure),
                };
            }
            Route::System { operation, input } => {
                let Some(result) = self
                    .cancellable_read(
                        cancel,
                        client.request(destination, operation, input.clone()),
                    )
                    .await
                else {
                    return error(499, "Request cancelled");
                };
                result
            }
            Route::Admin(operation) => {
                let deadline = admin_timeout(operation, REQUEST_TIMEOUT);
                let result = if deadline.is_some() && can_replay(operation) {
                    self.cancellable_read(cancel, client.admin(destination, body))
                        .await
                } else {
                    // Without a deadline, the page going away gives up what the
                    // protocol lets a client abandon. Any other write runs to
                    // its end once sent, so it is not left half done.
                    let abandonable = deadline.is_none() && abandonable(operation, &body["input"]);
                    let _protected =
                        (deadline.is_none() && !abandonable).then(|| self.protect_write());
                    let sent = AtomicBool::new(false);
                    let request = async {
                        let _guard = client.wait_for_switch().await;
                        let request = client.admin_tracked(destination, body, Some(&sent));
                        match deadline {
                            Some(duration) => timeout(duration, request).await,
                            None => Ok(request.await),
                        }
                    };
                    if abandonable {
                        self.cancellable(cancel, request).await
                    } else {
                        self.cancellable_write(cancel, &sent, request).await
                    }
                };
                let Some(result) = result else {
                    return error(499, "Request cancelled");
                };
                result
            }
            Route::Read {
                operation,
                input,
                scope,
            } => {
                let Some(result) = self
                    .cancellable_read(
                        cancel,
                        client.read(destination, operation, input.clone(), scope),
                    )
                    .await
                else {
                    return error(499, "Request cancelled");
                };
                result
            }
        };
        match outcome {
            Ok(Ok(result)) => reply(&json!({"schemaVersion":1,"result":result})),
            Ok(Err(failure)) => failed(&failure),
            Err(_) => error(
                504,
                "Request timed out. Refresh and verify the result before retrying.",
            ),
        }
    }
}

#[tauri::command]
async fn dashboard_request(
    state: tauri::State<'_, DesktopState>,
    path: String,
    method: String,
    body: Option<Value>,
    destination: Option<String>,
    cancel_id: Option<String>,
) -> Result<Value, ()> {
    Ok(state
        .dispatch(
            destination.as_deref().unwrap_or_default(),
            &path,
            &method,
            body.unwrap_or(Value::Null),
            cancel_id.as_deref(),
        )
        .await)
}

/// Stop a request the page no longer waits for.
#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri passes command arguments by value"
)]
fn dashboard_cancel(state: tauri::State<'_, DesktopState>, cancel_id: String) {
    state.cancel(&cancel_id);
}

fn save_export(path: &Path, mut source: impl Read) -> Result<(), &'static str> {
    let parent = path.parent().ok_or("Invalid export destination")?;
    let mut file =
        tempfile::NamedTempFile::new_in(parent).map_err(|_| "Export could not be saved")?;
    io::copy(&mut source, &mut file).map_err(|_| "Export could not be saved")?;
    file.as_file()
        .sync_all()
        .map_err(|_| "Export could not be saved")?;
    file.persist(path)
        .map_err(|_| "Export could not be saved")?;
    Ok(())
}

/// Saves the verified stage. Only a saved export removes it, so that a failed
/// one can be saved elsewhere.
async fn save_stage(
    client: &SystemConnection,
    transfer: &Value,
    path: PathBuf,
) -> Result<(), &'static str> {
    let file = client
        .export_file(transfer)
        .await
        .map_err(|_| "Export integrity verification failed")?;
    tauri::async_runtime::spawn_blocking(move || save_export(&path, file))
        .await
        .map_err(|_| "Export could not be saved")??;
    if let Some(id) = transfer["stageId"].as_str() {
        // The export is saved. What stays behind is removed on exit.
        let _ = client.remove_stage(id);
    }
    Ok(())
}

#[tauri::command]
async fn dashboard_save_export(
    app: tauri::AppHandle,
    state: tauri::State<'_, DesktopState>,
    transfer: Value,
) -> Result<(), &'static str> {
    let chosen = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .add_filter("JSON Lines", &["jsonl"])
            .set_file_name("memnive-export.jsonl")
            .blocking_save_file()
    })
    .await
    .map_err(|_| "Export could not be saved")?;
    let Some(path) = chosen else {
        return Ok(());
    };
    let path = path.into_path().map_err(|_| "Invalid export destination")?;
    save_stage(&state.client, &transfer, path).await
}

fn paths(args: impl Iterator<Item = OsString>) -> Result<PlatformPaths, String> {
    let mut args = args;
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--home")) {
        return Err("Usage: memnive-desktop --home <absolute-home>".into());
    }
    let home = args.next().ok_or("Missing Worker home")?;
    if args.next().is_some() {
        return Err("Unknown Desktop option".into());
    }
    PlatformPaths::for_home(&PathBuf::from(home)).map_err(|error| error.to_string())
}

fn context() -> tauri::Context {
    tauri::generate_context!()
}

fn main() {
    let paths = match paths(std::env::args_os().skip(1)) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let executable = match std::env::current_exe() {
        Ok(desktop) => desktop.with_file_name(format!("memnive{}", std::env::consts::EXE_SUFFIX)),
        Err(error) => {
            eprintln!("Unable to locate the memnive executable: {error}");
            std::process::exit(1);
        }
    };
    // Wayland shows the icon of the launcher named after the program:
    // the memnive.desktop that `memnive install` writes.
    #[cfg(target_os = "linux")]
    glib::set_prgname(Some("memnive"));
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(DesktopState::new(paths, executable))
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                defer_close(window, api);
            }
        })
        .on_page_load(|webview, page| {
            if matches!(page.event(), PageLoadEvent::Started) {
                webview
                    .state::<DesktopState>()
                    .page_generation
                    .send_modify(|generation| *generation += 1);
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                handle
                    .state::<DesktopState>()
                    .client
                    .keep_worker_alive()
                    .await;
            });
            if std::env::var_os("MEMNIVE_DESKTOP_PARENT_PIPE").as_deref() == Some("1".as_ref()) {
                let app = app.handle().clone();
                std::thread::Builder::new()
                    .name("dashboard-parent".into())
                    .spawn(move || {
                        // The CLI closes this pipe on shutdown or when it exits.
                        let _ = io::stdin().read_exact(&mut [0]);
                        app.exit(0);
                    })?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            dashboard_request,
            dashboard_cancel,
            dashboard_save_export
        ])
        .build(context())
        .expect("Unable to build Memnive Desktop")
        .run(|app, event| match event {
            tauri::RunEvent::Ready => show_dock_icon(),
            tauri::RunEvent::ExitRequested { code, api, .. } => {
                defer_exit(app, code.unwrap_or(0), &api);
            }
            tauri::RunEvent::Exit => {
                let state = app.state::<DesktopState>();
                // Quit in the macOS menu comes here without an exit request.
                tauri::async_runtime::block_on(state.finish_protected_writes());
                state.client.close_stages();
            }
            _ => {}
        });
}

/// Keeps the window open, and says why, until the protected writes end. A
/// window that closed at once would leave the app running out of sight.
fn defer_close(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    let state = window.state::<DesktopState>();
    if *state.protected_writes.borrow() == 0 {
        return;
    }
    api.prevent_close();
    if state.closing.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = window.set_title(WAITING_TITLE);
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        let state = window.state::<DesktopState>();
        state.protected_writes_done().await;
        state.closing.store(false, Ordering::Release);
        // Asked again, so that a write the page started meanwhile defers it.
        let _ = window.close();
    });
}

/// Leaves the app running until its protected writes end, then exits.
fn defer_exit(app: &tauri::AppHandle, code: i32, api: &tauri::ExitRequestApi) {
    let state = app.state::<DesktopState>();
    if *state.protected_writes.borrow() == 0 {
        return;
    }
    api.prevent_exit();
    if state.exiting.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<DesktopState>();
        state.finish_protected_writes().await;
        // A write that starts before this exit is handled defers it again.
        state.exiting.store(false, Ordering::Release);
        app.exit(code);
    });
}

/// Outside an app bundle, macOS shows the generic executable icon in the Dock.
#[cfg(target_os = "macos")]
fn show_dock_icon() {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(include_bytes!("../icons/icon.png"));
    if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(main_thread);
        // SAFETY: AppKit is used on the main thread with a decoded image.
        unsafe { app.setApplicationIconImage(Some(&icon)) };
    }
}

/// Windows embeds the icon in the executable. On Linux, X11 gets it from the
/// window and Wayland from the launcher.
#[cfg(not(target_os = "macos"))]
fn show_dock_icon() {}

#[cfg(test)]
mod tests {
    use super::*;
    use memnive::{
        ipc::{LocalListener, LocalStream},
        platform::WorkerLease,
    };
    use memnive_protocol::frame::encode_frame;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_frame(socket: &mut dyn LocalStream) -> Value {
        let length = socket.read_u32().await.unwrap() as usize;
        let mut frame = vec![0; length];
        socket.read_exact(&mut frame).await.unwrap();
        serde_json::from_slice(&frame).unwrap()
    }

    #[derive(Clone, Copy)]
    enum Abandon {
        Reload,
        Cancel,
    }

    #[tokio::test]
    async fn reloading_or_cancelling_closes_the_history_worker_connection() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
            .await
            .unwrap();
        let state = DesktopState::new(paths, home.path().join("unused-executable"));
        let exercise = async {
            for abandon in [Abandon::Reload, Abandon::Cancel] {
                for operation in ["admin.history.scan", "admin.history.import"] {
                    let body = json!({
                        "schemaVersion": 1, "operation": operation, "input": {},
                        "expectedConfigRevision": 0
                    });
                    let request =
                        state.request("/api/dashboard/admin", "POST", body, Some("history"));
                    let worker = async {
                        let mut socket = listener.accept().await.unwrap();
                        let hello = read_frame(&mut *socket).await;
                        assert_eq!(hello["method"], "system.hello");
                        let result = json!({
                            "protocolVersion": 1, "connectionKind": "global-admin",
                            "connectionId": "018f47a2-1234-7123-8123-123456789abc"
                        });
                        let response = json!({"jsonrpc":"2.0", "id":hello["id"], "result":result});
                        socket
                            .write_all(&encode_frame(&response).unwrap())
                            .await
                            .unwrap();
                        let call = read_frame(&mut *socket).await;
                        assert_eq!(call["params"]["operation"], operation);
                        match abandon {
                            Abandon::Reload => state
                                .page_generation
                                .send_modify(|generation| *generation += 1),
                            Abandon::Cancel => state.cancel("history"),
                        }
                        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
                    };
                    let (response, ()) = tokio::join!(request, worker);
                    assert_eq!(response["status"], 499);
                    assert!(state.cancels.lock().unwrap().running.is_empty());
                }
            }
        };
        timeout(Duration::from_secs(5), exercise)
            .await
            .expect("native history cancellation timed out");
    }

    #[tokio::test]
    async fn a_sent_write_without_a_deadline_outlives_the_page_but_its_preview_does_not() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
            .await
            .unwrap();
        let state = DesktopState::new(paths, home.path().join("unused-executable"));
        let exercise = async {
            for (operation, input, finishes) in [
                ("admin.backup.restore", json!({}), true),
                ("admin.scope.delete", json!({}), true),
                ("admin.persona.delete", json!({"dryRun":false}), true),
                ("admin.persona.belief.delete", json!({"dryRun":false}), true),
                ("admin.knowledge.rebuild", json!({"mode":"execute"}), true),
                ("admin.backup.restore", json!({"dryRun":true}), false),
                ("admin.knowledge.rebuild", json!({"mode":"preview"}), false),
                ("admin.scope.delete.preview", json!({}), false),
                // Export keeps waiting so a written stage cannot be orphaned.
                ("admin.data.export", json!({}), true),
                // Testing a provider writes nothing that giving it up would leave half done.
                ("admin.provider.test", json!({}), false),
            ] {
                let mut body = json!({
                    "schemaVersion":1, "operation":operation, "input":input,
                    "expectedConfigRevision":0
                });
                if operation.starts_with("admin.knowledge.") || operation == "admin.data.export" {
                    body["scopeId"] = json!("018f47a2-1234-4123-8123-123456789abc");
                }
                let request = state.request("/api/dashboard/admin", "POST", body, Some("write"));
                let worker = async {
                    let mut socket = listener.accept().await.unwrap();
                    let hello = read_frame(&mut *socket).await;
                    let mut result = json!({
                        "protocolVersion":1, "connectionKind":hello["params"]["connectionKind"],
                        "connectionId":"018f47a2-1234-7123-8123-123456789abc"
                    });
                    if let Some(scope) = hello["params"].get("scopeId") {
                        result["scopeId"] = scope.clone();
                    }
                    let response = json!({"jsonrpc":"2.0","id":hello["id"],"result":result});
                    socket
                        .write_all(&encode_frame(&response).unwrap())
                        .await
                        .unwrap();
                    let call = read_frame(&mut *socket).await;
                    assert_eq!(call["params"]["operation"], operation);
                    state
                        .page_generation
                        .send_modify(|generation| *generation += 1);
                    if finishes {
                        tokio::task::yield_now().await;
                        let response =
                            json!({"jsonrpc":"2.0","id":call["id"],"result":{"saved":true}});
                        socket
                            .write_all(&encode_frame(&response).unwrap())
                            .await
                            .unwrap();
                    } else {
                        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
                    }
                };
                let (response, ()) = tokio::join!(request, worker);
                let status = if finishes { 200 } else { 499 };
                assert_eq!(response["status"], status, "{operation} {input}");
                assert!(state.cancels.lock().unwrap().running.is_empty());
            }
        };
        timeout(Duration::from_secs(5), exercise)
            .await
            .expect("native write timed out");
    }

    #[tokio::test]
    async fn an_exit_waits_for_a_sent_protected_write_and_gives_up_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
            .await
            .unwrap();
        let state = DesktopState::new(paths, home.path().join("unused-executable"));
        let count = || *state.protected_writes.borrow();
        let request = |operation, input: Value| {
            let body = json!({
                "schemaVersion":1, "operation":operation, "input":input,
                "expectedConfigRevision":0
            });
            state.request("/api/dashboard/admin", "POST", body, None)
        };
        let exercise = async {
            // Without a protected write, an exit has nothing to wait for.
            state.finish_protected_writes().await;
            // An exit gives up what is neither protected nor held to a deadline.
            for (operation, input, protected, abandoned) in [
                ("admin.backup.restore", json!({}), true, false),
                ("admin.backup.restore", json!({"dryRun":true}), false, true),
                ("admin.provider.test", json!({}), false, true),
                ("admin.scope.create", json!({}), false, false),
            ] {
                let worker = async {
                    let mut socket = listener.accept().await.unwrap();
                    let hello = read_frame(&mut *socket).await;
                    assert_eq!(count(), usize::from(protected), "{operation} {input}");
                    let result = json!({
                        "protocolVersion":1, "connectionKind":hello["params"]["connectionKind"],
                        "connectionId":"018f47a2-1234-7123-8123-123456789abc"
                    });
                    let response = json!({"jsonrpc":"2.0","id":hello["id"],"result":result});
                    socket
                        .write_all(&encode_frame(&response).unwrap())
                        .await
                        .unwrap();
                    let call = read_frame(&mut *socket).await;
                    let exit = state.finish_protected_writes();
                    tokio::pin!(exit);
                    let waits = timeout(Duration::from_millis(50), exit.as_mut())
                        .await
                        .is_err();
                    assert_eq!(waits, protected, "{operation} {input}");
                    if abandoned {
                        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
                        return;
                    }
                    let response = json!({"jsonrpc":"2.0","id":call["id"],"result":{"saved":true}});
                    socket
                        .write_all(&encode_frame(&response).unwrap())
                        .await
                        .unwrap();
                    if waits {
                        exit.await;
                    }
                };
                let (response, ()) = tokio::join!(request(operation, input.clone()), worker);
                let status = if abandoned { 499 } else { 200 };
                assert_eq!(response["status"], status, "{operation} {input}");
                assert_eq!(count(), 0);
            }
            // One the Worker was not sent does not hold the exit.
            let (response, ()) = tokio::join!(request("admin.backup.restore", json!({})), async {
                let mut socket = listener.accept().await.unwrap();
                read_frame(&mut *socket).await;
                state.finish_protected_writes().await;
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            });
            assert_eq!(response["status"], 499);
        };
        timeout(Duration::from_secs(5), exercise)
            .await
            .expect("waiting for the write timed out");
    }

    #[tokio::test]
    async fn a_close_waits_for_a_protected_write_and_leaves_the_page_its_requests() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
            .await
            .unwrap();
        let state = DesktopState::new(paths, home.path().join("unused-executable"));
        let body = json!({
            "schemaVersion":1, "operation":"admin.backup.restore", "input":{},
            "expectedConfigRevision":0
        });
        let exercise = async {
            // Without a protected write, the window closes at once.
            state.protected_writes_done().await;
            let request = state.request("/api/dashboard/admin", "POST", body, Some("write"));
            let worker = async {
                let mut socket = listener.accept().await.unwrap();
                let hello = read_frame(&mut *socket).await;
                let result = json!({
                    "protocolVersion":1, "connectionKind":hello["params"]["connectionKind"],
                    "connectionId":"018f47a2-1234-7123-8123-123456789abc"
                });
                let response = json!({"jsonrpc":"2.0","id":hello["id"],"result":result});
                socket
                    .write_all(&encode_frame(&response).unwrap())
                    .await
                    .unwrap();
                let call = read_frame(&mut *socket).await;
                let close = state.protected_writes_done();
                tokio::pin!(close);
                assert!(
                    timeout(Duration::from_millis(50), close.as_mut())
                        .await
                        .is_err()
                );
                // The page stays in the window, so nothing of it is given up.
                assert_eq!(*state.page_generation.borrow(), 0);
                assert!(state.cancels.lock().unwrap().running.contains_key("write"));
                let response = json!({"jsonrpc":"2.0","id":call["id"],"result":{"saved":true}});
                socket
                    .write_all(&encode_frame(&response).unwrap())
                    .await
                    .unwrap();
                close.await;
            };
            let (response, ()) = tokio::join!(request, worker);
            assert_eq!(response["status"], 200);
            assert_eq!(*state.protected_writes.borrow(), 0);
        };
        timeout(Duration::from_secs(5), exercise)
            .await
            .expect("waiting for the write timed out");
    }

    #[tokio::test]
    async fn cancelled_write_resumes_only_a_sent_request_with_its_deadline() {
        let home = tempfile::tempdir().unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            PathBuf::new(),
        );
        for dispatched in [false, true] {
            let sent = AtomicBool::new(false);
            let request = timeout(Duration::from_millis(20), async {
                sent.store(dispatched, Ordering::Release);
                state.cancel("write");
                std::future::pending::<()>().await;
            });
            let result = state.cancellable_write(Some("write"), &sent, request).await;
            assert_eq!(result.is_some_and(|outcome| outcome.is_err()), dispatched);
            assert!(state.cancels.lock().unwrap().running.is_empty());
        }
    }

    #[tokio::test]
    async fn admin_writes_cancel_only_before_dispatch_and_reads_can_abandon_replies() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
            .await
            .unwrap();
        let state = DesktopState::new(paths, home.path().join("unused-executable"));
        let request = |operation, id| {
            let body = json!({
                "schemaVersion":1, "operation":operation,
                "input":{}, "expectedConfigRevision":0
            });
            state.request("/api/dashboard/admin", "POST", body, Some(id))
        };
        let write = "admin.scope.create";
        timeout(Duration::from_secs(5), async {
            let (response, ()) = tokio::join!(request(write, "opening"), async {
                let mut socket = listener.accept().await.unwrap();
                assert_eq!(read_frame(&mut *socket).await["method"], "system.hello");
                state.cancel("opening");
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            });
            assert_eq!(response["status"], 499);
            for (operation, status) in [(write, 200), ("admin.scope.list", 499)] {
                let (response, ()) = tokio::join!(request(operation, "active"), async {
                    let mut socket = listener.accept().await.unwrap();
                    let hello = read_frame(&mut *socket).await;
                    let result = json!({
                        "protocolVersion":1, "connectionKind":hello["params"]["connectionKind"],
                        "connectionId":"018f47a2-1234-7123-8123-123456789abc"
                    });
                    let response = json!({"jsonrpc":"2.0","id":hello["id"],"result":result});
                    socket
                        .write_all(&encode_frame(&response).unwrap())
                        .await
                        .unwrap();
                    let call = read_frame(&mut *socket).await;
                    assert_eq!(call["params"]["operation"], operation);
                    if operation == write {
                        let (queued, ()) = tokio::join!(biased; request(write, "queued"), async {
                            state.cancel("queued");
                        });
                        assert_eq!(queued["status"], 499);
                    }
                    state.cancel("active");
                    tokio::task::yield_now().await;
                    if operation == write {
                        let response =
                            json!({"jsonrpc":"2.0","id":call["id"],"result":{"saved":true}});
                        socket
                            .write_all(&encode_frame(&response).unwrap())
                            .await
                            .unwrap();
                    } else {
                        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
                    }
                });
                assert_eq!(response["status"], status, "{operation}");
                if operation == write {
                    assert_eq!(response["body"]["result"]["saved"], true);
                }
            }
        })
        .await
        .expect("admin cancellation timed out");
    }

    #[tokio::test]
    async fn reads_system_and_heartbeat_can_abort_while_waiting_for_switch() {
        let home = tempfile::tempdir().unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("unused"),
        );
        // Keep the switch queued before it can start a child.
        let _guard = state.client.wait_for_switch().await;
        let job = state
            .client
            .remote(&json!({"action":"join","port":1234}), ())
            .await
            .unwrap();
        for (path, body) in [
            ("/api/heartbeat", json!({"schemaVersion":1})),
            (
                "/api/dashboard/admin",
                json!({"schemaVersion":1,"operation":"admin.scope.create","input":{"name":"test"}}),
            ),
            (
                "/api/dashboard/system",
                json!({"schemaVersion":1,"operation":"system.status","input":{}}),
            ),
            (
                "/api/dashboard/read",
                json!({"schemaVersion":1,"operation":"profile.history","input":{}}),
            ),
        ] {
            let request = state.request(path, "POST", body, Some("read"));
            let abort = async {
                assert!(state.cancels.lock().unwrap().running.contains_key("read"));
                state.cancel("read");
            };
            let (response, ()) = timeout(Duration::from_secs(2), async {
                tokio::join!(biased; request, abort)
            })
            .await
            .unwrap();
            assert_eq!(response["status"], 499, "{path}");
            assert!(state.cancels.lock().unwrap().running.is_empty());
            assert_eq!(state.requests.available_permits(), REQUEST_LIMIT);
        }
        state
            .client
            .remote(&json!({"action":"cancel","jobId":job["job"]["id"]}), ())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn read_cancellation_drops_pending_response_and_registration() {
        let home = tempfile::tempdir().unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("unused"),
        );
        for reload in [false, true] {
            let request = state.cancellable_read(Some("read"), async {
                assert!(state.cancels.lock().unwrap().running.contains_key("read"));
                if reload {
                    state
                        .page_generation
                        .send_modify(|generation| *generation += 1);
                } else {
                    state.cancel("read");
                }
                std::future::pending::<()>().await;
            });
            assert!(
                timeout(Duration::from_secs(1), request)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(state.cancels.lock().unwrap().running.is_empty());
        }
    }

    #[tokio::test]
    async fn early_cancellation_is_bounded_and_consumed_once() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let state = DesktopState::new(paths, home.path().join("unused-executable"));
        for i in 0..=REQUEST_LIMIT {
            state.cancel(&i.to_string());
        }
        state.cancel("early");
        state.cancel("early");
        assert_eq!(state.cancels.lock().unwrap().early.len(), REQUEST_LIMIT);
        assert_eq!(state.cancellable(Some("0"), async { 1 }).await, Some(1));
        assert_eq!(
            state
                .cancellable(Some("early"), async { panic!("already cancelled") })
                .await,
            None::<()>
        );
        assert_eq!(state.cancellable(Some("early"), async { 2 }).await, Some(2));
    }

    /// GTK drops a larger icon without a warning, and the X11 window has none.
    #[cfg(not(windows))]
    #[test]
    fn window_icon_fits_the_gtk_limit() {
        let context = context();
        let icon = context.default_window_icon().unwrap();
        assert!(2 + icon.width() * icon.height() <= 262_144);
    }

    #[test]
    fn home_is_explicit_and_absolute() {
        for args in [
            vec![],
            vec!["--home"],
            vec!["--home", "relative"],
            vec!["--home", "/tmp", "--extra"],
        ] {
            assert!(paths(args.into_iter().map(OsString::from)).is_err());
        }
    }

    #[test]
    fn saving_a_large_export_is_atomic_on_read_failure() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("source failed"))
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("export.jsonl");
        let bytes = 8 * 1024 * 1024 + 1;
        save_export(&path, io::repeat(b'x').take(bytes)).unwrap();
        assert!(save_export(&path, Broken).is_err());
        assert_eq!(path.metadata().unwrap().len(), bytes);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn session_has_the_shared_shape_and_admission_limit_without_a_worker() {
        let home = tempfile::tempdir().unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("memnive-test"),
        );
        let mut active = Vec::new();
        for _ in 1..REQUEST_LIMIT {
            active.push(state.requests.try_acquire().unwrap());
        }
        let response = state
            .request("/api/session", "GET", Value::Null, None)
            .await;
        assert_eq!(
            response,
            json!({"status":200,"body":{
                "schemaVersion": 1,
                "csrfToken": "native-dashboard",
                "destination": memnive::encoding::sha256_hex([]),
                "applicationVersion": env!("CARGO_PKG_VERSION"),
            }})
        );
        let status = state
            .dispatch(
                "",
                "/api/dashboard/remote",
                "POST",
                json!({"schemaVersion":1,"action":"status"}),
                None,
            )
            .await;
        assert_eq!(
            status,
            reply(
                &json!({"schemaVersion":1,"mode":"standalone","destination":response["body"]["destination"]})
            )
        );
        for destination in ["", "stale"] {
            let write = state.dispatch(destination,"/api/dashboard/admin","POST",json!({"schemaVersion":1,"operation":"admin.scope.create","input":{"name":"stale"},"expectedConfigRevision":0}),None).await;
            assert_eq!(write["status"], 412);
        }
        active.push(state.requests.try_acquire().unwrap());
        assert_eq!(
            state
                .request("/api/session", "GET", Value::Null, None)
                .await["status"],
            429
        );
    }

    #[tokio::test]
    async fn dashboard_uses_worker_and_rejects_arbitrary_endpoints_and_paths() {
        let home = tempfile::tempdir().unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("memnive-test"),
        );
        memnive::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let mut worker = memnive::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        worker.listen().await.unwrap();
        let status = state
            .request(
                "/api/dashboard/system",
                "POST",
                json!({"schemaVersion":1.0,"operation":"system.status","input":{}}),
                None,
            )
            .await;
        assert_eq!(status["body"]["result"]["value"]["workerState"], "ready");
        for operation in [
            "admin.scope.list",
            "admin.database.status",
            "admin.provider.list",
            "admin.backup.list",
        ] {
            let response = state
                .request(
                    "/api/dashboard/admin",
                    "POST",
                    json!({"schemaVersion":1,"operation":operation,"input":{}}),
                    None,
                )
                .await;
            assert_eq!(response["status"], 200, "{operation}: {response}");
        }
        let denied = state
            .request(
                "/api/dashboard/system",
                "POST",
                json!({"schemaVersion":1,"operation":"admin.data.purge","input":{}}),
                None,
            )
            .await;
        assert_eq!(denied["status"], 400);
        let denied = state
            .request(
                "/api/dashboard/admin",
                "POST",
                json!({"schemaVersion":1,"operation":"admin.scope.create","input":{"name":"synthetic"}}), None)
            .await;
        assert_eq!(denied["status"], 409, "{denied}");
        assert_eq!(
            denied["body"],
            json!({"schemaVersion":1,"error":{"code":409,"message":"dashboard request failed","workerCode":"CONFLICT"}})
        );
        // Reads pass the operation and its input to the Worker and return its result.
        let history = state
            .request(
                "/api/dashboard/read",
                "POST",
                json!({"schemaVersion":1,"operation":"profile.history","input":{}}),
                None,
            )
            .await;
        assert_eq!(history["status"], 200, "{history}");
        assert_eq!(history["body"]["result"]["ok"], true, "{history}");
        let value = &history["body"]["result"]["value"];
        assert_eq!(value.get("profile"), Some(&Value::Null), "{history}");
        assert!(value["knownAt"].is_string(), "{history}");
        let invalid = state
            .request(
                "/api/dashboard/read",
                "POST",
                json!({"schemaVersion":1,"operation":"memory.search","input":{}}),
                None,
            )
            .await;
        assert_eq!(invalid["status"], 400, "{invalid}");
        assert_eq!(invalid["body"]["error"]["workerCode"], "INVALID_ARGUMENT");
        assert_eq!(
            state
                .request("/api/arbitrary", "POST", json!({}), None)
                .await["status"],
            404
        );
        drop(state);
        assert!(worker.status().await.is_ok());
        worker.shutdown().await.unwrap();
    }

    /// The Scope page shows this count before it empties a log.
    #[tokio::test]
    async fn purge_previews_count_a_log_without_a_period() {
        let home = tempfile::tempdir().unwrap();
        memnive::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let mut worker = memnive::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        worker.listen().await.unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("memnive-test"),
        );
        let admin = async |operation: &str, input: Value, scope: Option<&Value>| {
            let revision = state
                .request(
                    "/api/dashboard/admin",
                    "POST",
                    json!({"schemaVersion":1,"operation":"admin.config.get","input":{"key":"revision"}}),
                    None,
                )
                .await["body"]["result"]["result"]["value"]["value"]
                .clone();
            let mut body = json!({
                "schemaVersion":1,"operation":operation,"input":input,
                "expectedConfigRevision":revision
            });
            if let Some(scope) = scope {
                body["scopeId"] = scope.clone();
            }
            let response = state
                .request("/api/dashboard/admin", "POST", body, None)
                .await;
            assert_eq!(response["status"], 200, "{operation}: {response}");
            response["body"]["result"]["result"]["value"].clone()
        };
        let main =
            admin("admin.scope.create", json!({"name":"main"}), None).await["scopeId"].take();
        let log = admin("admin.scope.create", json!({"logOf":main}), None).await["scopeId"].take();
        for (scope, count) in [(&main, Value::Null), (&log, json!(0))] {
            let input = json!({"scopeId":scope,"confirmedScopeId":scope,"dryRun":true});
            let plan = admin("admin.data.purge", input, Some(scope)).await;
            assert_eq!(plan["status"], "planned", "{plan}");
            assert_eq!(plan["recordCount"], count, "{plan}");
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn stages_verify_integrity_and_save_atomically() {
        let home = tempfile::tempdir().unwrap();
        memnive::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let mut worker = memnive::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        worker.listen().await.unwrap();
        let state = DesktopState::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("memnive-test"),
        );
        let created = state
            .request(
                "/api/dashboard/admin",
                "POST",
                json!({"schemaVersion":1,"operation":"admin.scope.create","expectedConfigRevision":0,"input":{"name":"export"}}), None)
            .await;
        assert_eq!(created["status"], 200, "{created}");
        let scope = &created["body"]["result"]["result"]["value"]["scopeId"];
        let export = json!({"schemaVersion":1,"operation":"admin.data.export","input":{"scopeId":scope},"scopeId":scope,"expectedConfigRevision":0,"transfer":{"kind":"export"}});
        let response = state
            .request("/api/dashboard/admin", "POST", export, None)
            .await;
        assert_eq!(response["status"], 200, "{response}");
        let transfer = &response["body"]["result"]["transfer"];
        // A place that cannot be written keeps the export for another one.
        let missing = home.path().join("missing").join("saved.jsonl");
        assert!(save_stage(&state.client, transfer, missing).await.is_err());
        let destination = home.path().join("saved.jsonl");
        save_stage(&state.client, transfer, destination.clone())
            .await
            .unwrap();
        assert_eq!(
            state.client.export_file(transfer).await.unwrap_err().status,
            404
        );
        assert_eq!(
            destination.metadata().unwrap().len(),
            transfer["sizeBytes"].as_u64().unwrap()
        );
        // The saved export removed its stage, which the page takes as cleaned up.
        let id = transfer["stageId"].as_str().unwrap();
        let stage_path = format!("/api/dashboard/stage/{id}");
        assert_eq!(
            state
                .request(&stage_path, "DELETE", json!({"schemaVersion":1}), None)
                .await["status"],
            404
        );
        worker.shutdown().await.unwrap();
    }
}

#[cfg(all(test, unix))]
mod switch_tests;
