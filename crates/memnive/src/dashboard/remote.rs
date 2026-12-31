use super::{Contract, Failure, SystemConnection};
use crate::{WorkerSettings, capture::Store, platform::PlatformPaths};
use serde::Serialize;
use serde_json::{Value, json};
use std::{io, process::Stdio, sync::Arc};
use tokio::{
    process::Command,
    sync::{Mutex, Notify, RwLock, RwLockReadGuard, oneshot},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Remote {
    job: Arc<Mutex<Option<Job>>>,
    gate: Arc<RwLock<()>>,
    finished: Arc<Notify>,
}

#[derive(Serialize)]
struct Job {
    id: String,
    operation: String,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transfer: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rejected: Option<Value>,
    #[serde(skip)]
    port: Option<u16>,
    #[serde(skip)]
    expected: Option<String>,
    #[serde(skip)]
    cancel: Option<oneshot::Sender<()>>,
}

impl Job {
    fn stops_worker(&self) -> bool {
        self.state == "running"
            || (self.state == "planning" && matches!(self.transfer, Some("memories" | "database")))
    }
}

impl SystemConnection {
    pub fn destination(&self) -> Result<String, Failure> {
        WorkerSettings::destination(&self.paths)
            .map(|(_, id)| id)
            .map_err(|_| Failure::internal())
    }

    pub(super) fn check_destination(&self, expected: &str) -> Result<(), Failure> {
        if expected.is_empty() || expected != self.destination()? {
            return Err(Failure::new(412, "Dashboard destination changed"));
        }
        Ok(())
    }

    /// Wait outside the transport deadline, including for a replacement Worker to start.
    pub async fn wait_for_switch(&self) -> RwLockReadGuard<'_, ()> {
        loop {
            let finished = self.remote.finished.notified();
            let guard = self.remote.gate.read().await;
            // The job can reach the page before the spawned writer is polled.
            if !self
                .remote
                .job
                .lock()
                .await
                .as_ref()
                .is_some_and(Job::stops_worker)
            {
                return guard;
            }
            drop(guard);
            finished.await;
        }
    }

    fn status(paths: &PlatformPaths) -> io::Result<Value> {
        let (settings, destination) = WorkerSettings::destination(paths)?;
        let mut state = json!({"schemaVersion":1,"destination":destination,"mode":"standalone"});
        if let Some(settings) = settings {
            let (host, port) = settings.address();
            if let Some(port) = port {
                state["port"] = json!(port);
            }
            if let Some(host) = host {
                state["mode"] = json!(if settings.is_client() {
                    "online"
                } else {
                    "offline"
                });
                state["host"] = json!(host);
                if let Some(pending) = Store::upstream_pending(paths, &settings)? {
                    state["pending"] = json!(pending);
                }
            } else if settings.is_server() {
                state["mode"] = json!("server");
                if let Some(host) =
                    crate::platform::environment::hostname().filter(|s| !s.is_empty())
                {
                    state["host"] = json!(host);
                }
            }
        }
        Ok(state)
    }

    pub async fn remote(
        &self,
        body: &Value,
        active: impl Send + 'static,
    ) -> Result<Value, Failure> {
        let mut slot = self.remote.job.lock().await;
        let id = body["jobId"].as_str();
        let action = body["action"].as_str();
        // A broken settings or queue file must not keep the child's stdin open.
        if action == Some("cancel")
            && let Some(job) = slot.as_mut().filter(|j| Some(j.id.as_str()) == id)
        {
            job.cancel.take();
            if job.state != "running" {
                *slot = None;
            }
        }
        // Keep the current-thread runtime free so cancellation can close stdin during the queue scan.
        let paths = self.paths.clone();
        let mut state = tokio::task::spawn_blocking(move || Self::status(&paths))
            .await
            .map_err(|_| Failure::internal())?
            .map_err(|_| Failure::internal())?;
        let conflict = || Failure::new(409, "Remote operation unavailable");
        match action {
            Some("status" | "cancel") => (),
            Some("plan" | "run" | "join") => {
                let join = action == Some("join");
                if action != Some("run") {
                    let operation = if join {
                        "join"
                    } else {
                        body["operation"]
                            .as_str()
                            .filter(|op| *op != "join")
                            .ok_or_else(conflict)?
                    };
                    let transfer = match (operation, body.get("transfer")) {
                        (_, None) => None,
                        ("offline", Some(value)) if value == "download" => Some("download"),
                        ("online", Some(value)) if value == "memories" => Some("memories"),
                        ("online", Some(value)) if value == "database" => Some("database"),
                        _ => return Err(conflict()),
                    };
                    if slot
                        .as_ref()
                        .is_some_and(|job| matches!(job.state, "planning" | "running"))
                        || !matches!(
                            (state["mode"].as_str(), operation),
                            (Some("standalone"), "serve" | "join")
                                | (Some("server"), "unserve")
                                | (Some("online"), "offline" | "leave")
                                | (Some("offline"), "online" | "leave")
                        )
                    {
                        return Err(conflict());
                    }
                    let port = if join || operation == "serve" {
                        let port = body["port"]
                            .as_f64()
                            .filter(|p| p.fract() == 0.0 && (1.0..=f64::from(u16::MAX)).contains(p))
                            .ok_or_else(|| Failure::new(400, "Invalid port"))?;
                        Some(port as u16)
                    } else {
                        None
                    };
                    *slot = Some(Job {
                        port,
                        id: Uuid::new_v4().to_string(),
                        operation: operation.into(),
                        state: if join { "running" } else { "planning" },
                        transfer,
                        progress: None,
                        plan: None,
                        failure: None,
                        rejected: None,
                        expected: join.then(|| {
                            state["destination"]
                                .as_str()
                                .expect("destination")
                                .to_owned()
                        }),
                        cancel: None,
                    });
                } else {
                    let job = slot
                        .as_mut()
                        .filter(|job| Some(job.id.as_str()) == id && job.state == "planned")
                        .ok_or_else(conflict)?;
                    job.state = "running";
                }
                let job = slot.as_mut().expect("accepted job");
                let input = if join {
                    Some(json!({"host":body["host"],"code":body["code"]}))
                } else if job.state == "running" && job.transfer == Some("memories") {
                    Some(
                        body.get("destinations")
                            .cloned()
                            .unwrap_or_else(|| json!({})),
                    )
                } else {
                    None
                };
                self.start(job, input, active);
            }
            _ => return Err(Failure::new(400, "Invalid remote action")),
        }
        if let Some(job) = slot.as_ref() {
            state["job"] = json!(job);
        }
        if !Contract::RemoteState.valid(&state) {
            return Err(Failure::internal());
        }
        Ok(state)
    }
    fn start(&self, job: &mut Job, input: Option<Value>, active: impl Send + 'static) {
        let (tx, rx) = oneshot::channel();
        job.cancel = Some(tx);
        let id = job.id.clone();
        let running = job.state == "running";
        let mut command = Command::new(&self.executable);
        command
            .arg("--home")
            .arg(&self.paths.home)
            .arg("__remote")
            .arg(job.transfer.unwrap_or(&job.operation));
        if let Some(port) = job.port {
            command.arg("--port").arg(port.to_string());
        }
        if let Some(expected) = &job.expected {
            command.arg("--expected").arg(expected);
        }
        let jobs = Arc::downgrade(&self.remote.job);
        let gate = job.stops_worker().then(|| self.remote.gate.clone());
        let finished = self.remote.finished.clone();
        tokio::spawn(async move {
            let _active = active;
            let result = child(command, rx, gate, input, &jobs, &id)
                .await
                .unwrap_or(Value::Null);
            let Some(jobs) = jobs.upgrade() else { return };
            let mut slot = jobs.lock().await;
            if let Some(job) = slot.as_mut().filter(|j| j.id == id) {
                job.cancel = None;
                if running && result["mode"] == "online" && result["rejected"].is_array() {
                    job.progress = None;
                    job.state = "finished";
                    job.rejected = Some(result["rejected"].clone());
                } else if result["failure"] == "CANCELLED" || running && result["mode"].is_string()
                {
                    *slot = None;
                } else if !running
                    && result.get("plan").is_some()
                    && let Some(expected) = result["expected"].as_str()
                {
                    job.state = "planned";
                    job.expected = Some(expected.to_owned());
                    job.plan = Some(result["plan"].clone());
                } else {
                    job.progress = None;
                    job.state = "failed";
                    job.failure = Some(result["failure"].as_str().unwrap_or("FAILED").into());
                }
            }
            finished.notify_waiters();
        });
    }
}

async fn child(
    mut command: Command,
    mut cancel: oneshot::Receiver<()>,
    gate: Option<Arc<RwLock<()>>>,
    input: Option<Value>,
    jobs: &std::sync::Weak<Mutex<Option<Job>>>,
    id: &str,
) -> io::Result<Value> {
    let _guard = if let Some(gate) = gate {
        tokio::select! {
            biased;
            _ = &mut cancel => return Ok(json!({"failure":"CANCELLED"})),
            guard = gate.write_owned() => Some(guard),
        }
    } else {
        None
    };
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(json!({"failure":"CANCELLED"}));
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut pipe = child.stdin.take().expect("piped stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    if let Some(input) = input {
        let line = format!("{input}\n");
        tokio::select! {
            biased;
            _ = &mut cancel => {
                drop(pipe);
                child.wait().await?;
                return Ok(json!({"failure":"CANCELLED"}));
            }
            result = pipe.write_all(line.as_bytes()) => result?,
        }
    }
    let read = async {
        let mut result = Value::Null;
        let mut invalid = false;
        while let Some(line) = lines.next_line().await? {
            let message: Value = serde_json::from_str(&line)?;
            // Drain malformed output through child exit without publishing it to status.
            invalid |= !Contract::valid_remote_output(&message);
            if invalid {
                continue;
            }
            if let Some(progress) = message.get("progress") {
                if let Some(jobs) = jobs.upgrade()
                    && let Some(job) = jobs.lock().await.as_mut().filter(|job| job.id == id)
                {
                    job.progress = Some(progress.clone());
                }
            } else {
                result = message;
            }
        }
        child.wait().await?;
        Ok(if invalid { Value::Null } else { result })
    };
    tokio::pin!(read);
    tokio::select! {
        result = &mut read => result,
        _ = cancel => {
            drop(pipe);
            read.await
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn malformed_child_output_leaves_status_readable() {
    use std::{fs, os::unix::fs::PermissionsExt};
    for output in [
        r#"{"mode":"online","rejected":[]}"#,
        r#"{"failure":"UNKNOWN"}"#,
        r#"{"progress":{"stage":"bad"}}
{"mode":"online"}"#,
        r#"{"expected":"key","plan":{}}"#,
        r#"{"expected":"key"}"#,
    ] {
        let home = tempfile::tempdir().unwrap();
        let executable = home.path().join("child");
        fs::write(
            &executable,
            format!(
                "#!/bin/sh\ncase $4 in join) read -r line ;; esac\nprintf '%s\\n' '{output}'\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let system =
            SystemConnection::new(PlatformPaths::for_home(home.path()).unwrap(), executable);
        let request = if output.contains("expected") {
            json!({"action":"plan","operation":"serve","port":1234})
        } else {
            json!({"action":"join","port":1234,"host":"localhost","code":"test"})
        };
        let finished = system.remote.finished.notified();
        system.remote(&request, ()).await.unwrap();
        finished.await;
        let status = system
            .remote(&json!({"action":"status"}), ())
            .await
            .unwrap();
        assert_eq!(status["job"]["state"], "failed", "{output}");
        assert_eq!(status["job"]["failure"], "FAILED", "{output}");
    }
}
