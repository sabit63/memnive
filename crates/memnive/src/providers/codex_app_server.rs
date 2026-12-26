//! Bounded, sequential Codex metadata RPC; no threads or model execution.
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};

#[cfg(windows)]
use std::path::PathBuf;

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
pub(crate) fn command(environment: &BTreeMap<String, String>) -> std::io::Result<Command> {
    #[cfg(not(windows))]
    {
        unix_command("codex", environment)
    }

    #[cfg(windows)]
    {
        let mut command = Command::new(executable(environment)?);
        command.env_clear().envs(environment);
        Ok(command)
    }
}
/// Windows process creation appends only `.exe`, and its fallback also tries
/// relative PATH entries and the parent's PATH. Codex, including npm's
/// `codex.cmd`, is therefore resolved here from absolute entries of the
/// child's PATH, with no fallback to a bare name.
#[cfg(windows)]
pub(crate) fn executable(environment: &BTreeMap<String, String>) -> std::io::Result<PathBuf> {
    let paths = environment
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map_or("", |(_, paths)| paths.as_str());
    find_codex(paths).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Codex is not in an absolute PATH entry",
        )
    })
}
/// Preserve the caller's environment while restricting both executable and child lookup.
#[cfg(not(windows))]
pub(crate) fn unix_command(
    name: &str,
    environment: &BTreeMap<String, String>,
) -> std::io::Result<Command> {
    let paths = environment.get("PATH").map_or("", String::as_str);
    let mut command = crate::integration::command_from_path(paths, &[name]).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{name} is not in an absolute PATH entry"),
        )
    })?;
    command.envs(environment.iter().filter(|(key, _)| key.as_str() != "PATH"));
    Ok(command)
}
/// An empty or relative entry would resolve against the working directory,
/// which can be an untrusted project checkout, so only absolute ones count.
#[cfg(windows)]
pub(crate) fn find_codex(paths: &str) -> Option<PathBuf> {
    crate::platform::find_program(paths.as_ref(), &["codex.exe", "codex.cmd"])
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Process,
    Protocol,
    Timeout,
    Cancelled,
    Limit,
}
type Result<T> = std::result::Result<T, Error>;

pub(crate) struct Session {
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<Vec<u8>>,
    failure: watch::Receiver<Option<Error>>,
    task: Option<JoinHandle<()>>,
    next_id: u64,
    json_rpc: bool,
}
async fn cancelled(signal: &mut Option<watch::Receiver<bool>>) {
    if let Some(signal) = signal {
        loop {
            if *signal.borrow() {
                return;
            }
            if signal.changed().await.is_err() {
                break;
            }
        }
    }
    std::future::pending::<()>().await;
}
async fn failed(receiver: &mut watch::Receiver<Option<Error>>) -> Error {
    loop {
        if let Some(error) = *receiver.borrow() {
            return error;
        }
        if receiver.changed().await.is_err() {
            return Error::Process;
        }
    }
}
async fn line(
    stdout: &mut ChildStdout,
    buffer: &mut Vec<u8>,
    bytes: &mut usize,
    ended: &mut bool,
    skip_lf: &mut bool,
) -> Result<Option<Vec<u8>>> {
    let mut searched: usize = 0;
    loop {
        if *skip_lf && !buffer.is_empty() {
            if buffer[0] == b'\n' {
                buffer.remove(0);
                searched = searched.saturating_sub(1);
            }
            *skip_lf = false;
        }
        if let Some(offset) = buffer[searched..]
            .iter()
            .position(|b| matches!(*b, b'\n' | b'\r'))
        {
            let end = searched + offset;
            let mut row: Vec<u8> = buffer.drain(..=end).collect();
            *skip_lf = row.pop() == Some(b'\r');
            return Ok(Some(row));
        }
        if *ended {
            return Ok((!buffer.is_empty()).then(|| std::mem::take(buffer)));
        }
        let mut chunk = [0; 8192];
        let count = stdout.read(&mut chunk).await.map_err(|_| Error::Process)?;
        if count == 0 {
            *ended = true;
            continue;
        }
        *bytes += count;
        if *bytes > OUTPUT_LIMIT {
            return Err(Error::Limit);
        }
        searched = buffer.len();
        buffer.extend_from_slice(&chunk[..count]);
    }
}
async fn pump(stdout: &mut ChildStdout, sender: &mpsc::Sender<Vec<u8>>) -> Result<()> {
    let (mut buffer, mut bytes, mut ended, mut skip_lf) = (Vec::new(), 0, false, false);
    loop {
        let row = line(stdout, &mut buffer, &mut bytes, &mut ended, &mut skip_lf)
            .await?
            .ok_or(Error::Protocol)?;
        sender.send(row).await.map_err(|_| Error::Process)?;
    }
}
impl Session {
    pub(crate) async fn start(
        cwd: &Path,
        environment: &BTreeMap<String, String>,
        signal: Option<watch::Receiver<bool>>,
        timeout: Duration,
    ) -> Result<Self> {
        let mut command = command(environment).map_err(|_| Error::Process)?;
        command
            .args(["app-server", "--stdio"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            command.creation_flags(0x08000000);
            // The working directory is a project checkout.
            crate::platform::skip_working_directory_lookup(&mut command);
        }
        let mut session = Self::spawn(command, signal, timeout, false).await?;
        if let Err(error) = session.initialize().await {
            session.close().await;
            return Err(error);
        }
        Ok(session)
    }

    async fn initialize(&mut self) -> Result<()> {
        self.request(
            "initialize",
            &json!({
                "clientInfo":{"name":"memnive","version":"1"},
                "capabilities":{"experimentalApi":true}
            }),
        )
        .await?;
        self.write(&json!({"method":"initialized"})).await
    }
    pub(crate) async fn spawn(
        mut command: Command,
        mut signal: Option<watch::Receiver<bool>>,
        timeout: Duration,
        json_rpc: bool,
    ) -> Result<Self> {
        if signal.as_ref().is_some_and(|s| *s.borrow()) {
            return Err(Error::Cancelled);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().map_err(|_| Error::Process)?;
        let stdin = child.stdin.take().ok_or(Error::Process)?;
        let mut stdout = child.stdout.take().ok_or(Error::Process)?;
        let mut stderr = child.stderr.take().ok_or(Error::Process)?;
        let deadline = Instant::now() + timeout;
        let (sender, lines) = mpsc::channel(64);
        let (failure_sender, failure) = watch::channel(None);
        // The supervisor keeps the session-wide deadline and cumulative stdout
        // bound active between RPCs as well as while a request is waiting.
        let task = tokio::spawn(async move {
            let error_output = tokio::spawn(async move {
                let mut discard = [0; 8192];
                while matches!(stderr.read(&mut discard).await, Ok(n) if n > 0) {}
            });
            let error = tokio::select! {
                result = pump(&mut stdout, &sender) => result.unwrap_err(),
                _ = child.wait() => Error::Process,
                _ = tokio::time::sleep_until(deadline) => Error::Timeout,
                _ = cancelled(&mut signal) => Error::Cancelled,
                _ = sender.closed() => Error::Process,
            };
            let _ = failure_sender.send(Some(error));
            let _ = child.start_kill();
            let _ = child.wait().await;
            error_output.abort();
        });
        Ok(Self {
            stdin: Some(stdin),
            lines,
            failure,
            task: Some(task),
            next_id: 0,
            json_rpc,
        })
    }
    pub(crate) async fn notify(&mut self, method: &str) -> Result<()> {
        let mut message = json!({"method":method});
        if self.json_rpc {
            message["jsonrpc"] = json!("2.0");
        }
        self.write(&message).await
    }
    async fn write(&mut self, value: &Value) -> Result<()> {
        if let Some(error) = *self.failure.borrow() {
            return Err(error);
        }
        let mut bytes = serde_json::to_vec(value).map_err(|_| Error::Protocol)?;
        bytes.push(b'\n');
        let stdin = self.stdin.as_mut().ok_or(Error::Process)?;
        tokio::select! {
            result = stdin.write_all(&bytes) => result.map_err(|_| Error::Process),
            error = failed(&mut self.failure) => Err(error),
        }
    }
    pub(crate) async fn request(&mut self, method: &str, params: &Value) -> Result<Option<Value>> {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({"id":id,"method":method,"params":params});
        if self.json_rpc {
            message["jsonrpc"] = json!("2.0");
        }
        self.write(&message).await?;
        loop {
            let row = tokio::select! {
                value = self.lines.recv() => value.ok_or(Error::Protocol)?,
                error = failed(&mut self.failure) => return Err(error),
            };
            let value: Value = serde_json::from_str(&String::from_utf8_lossy(&row))
                .map_err(|_| Error::Protocol)?;
            let object = value.as_object().ok_or(Error::Protocol)?;
            if object.get("id").is_some_and(|v| !v.is_number()) {
                return Err(Error::Protocol);
            }
            if object.get("id").and_then(Value::as_f64) != Some(id as f64) {
                continue;
            }
            if object.contains_key("error") {
                return Err(Error::Protocol);
            }
            return Ok(object.get("result").cloned());
        }
    }
    pub(crate) async fn close(mut self) {
        self.lines.close();
        self.stdin.take();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

#[cfg(test)]
#[path = "codex_app_server_tests.rs"]
mod tests;
