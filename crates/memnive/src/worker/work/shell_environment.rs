use std::{
    collections::HashMap,
    io::{self, PipeReader, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Variables = HashMap<String, String>;

/// Where the shell writes its environment. Startup files may redirect stdout
/// to a log, which must not receive secrets. macOS bash closes 3 to 19 at login.
const REPORT_FD: libc::c_int = 20;

pub(in crate::worker) struct ShellEnvironment {
    lookup: OnceLock<Option<Lookup>>,
    wait: Duration,
    timeout: Duration,
    #[cfg(test)]
    program: Option<PathBuf>,
}

impl Default for ShellEnvironment {
    fn default() -> Self {
        Self {
            lookup: OnceLock::new(),
            wait: Duration::from_secs(3),
            timeout: Duration::from_secs(30),
            #[cfg(test)]
            program: None,
        }
    }
}

#[derive(Default)]
struct Report {
    variables: Mutex<Option<Variables>>,
    ready: Condvar,
    stop: AtomicBool,
}

struct Lookup {
    wait_until: Instant,
    report: Arc<Report>,
    thread: JoinHandle<()>,
}

impl ShellEnvironment {
    /// Runs `script` in place of the user's shell.
    #[cfg(test)]
    pub(in crate::worker) fn scripted(home: &Path, script: &str, wait: Duration) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let program = home.join("sh");
        // Sandboxed macOS can deny reopening the pipe via /dev/fd. Its sh
        // supports redirecting directly to the inherited multi-digit descriptor.
        #[cfg(target_os = "macos")]
        let script = script.replace(">/dev/fd/20", ">&20");
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            lookup: OnceLock::new(),
            wait,
            timeout: Duration::from_secs(5),
            program: Some(program),
        }
    }

    fn program(&self) -> Option<PathBuf> {
        #[cfg(test)]
        let path = self.program.clone()?;
        #[cfg(not(test))]
        let path = PathBuf::from(std::env::var_os("SHELL")?);
        if path.is_absolute()
            && matches!(
                path.file_name()?.to_str()?,
                "zsh" | "bash" | "fish" | "ksh" | "sh" | "dash"
            )
        {
            Some(path)
        } else {
            None
        }
    }

    fn start(&self) -> Option<Lookup> {
        let path = self.program()?;
        let report = Arc::new(Report::default());
        let sender = Arc::clone(&report);
        let start = Instant::now();
        let deadline = start + self.timeout;
        let thread = thread::Builder::new()
            .name("worker-shell".into())
            .spawn(move || {
                let variables = run(&path, deadline, &sender.stop).unwrap_or_default();
                *sender.variables.lock().expect("shell environment lock") = Some(variables);
                sender.ready.notify_all();
            })
            .ok()?;
        Some(Lookup {
            wait_until: start + self.wait,
            report,
            thread,
        })
    }

    /// Whether the shell has reported, or `None` if nothing has needed it yet.
    pub(super) fn reported(&self) -> Option<bool> {
        let report = &self.lookup.get()?.as_ref()?.report;
        let variables = report.variables.lock().expect("shell environment lock");
        Some(variables.is_some())
    }

    pub(super) fn get(&self, name: &str) -> Option<String> {
        let lookup = self.lookup.get_or_init(|| self.start()).as_ref()?;
        let report = &lookup.report;
        let mut variables = report.variables.lock().expect("shell environment lock");
        while variables.is_none() {
            let remaining = lookup.wait_until.checked_duration_since(Instant::now())?;
            variables = report
                .ready
                .wait_timeout(variables, remaining)
                .expect("shell environment lock")
                .0;
        }
        variables.as_ref()?.get(name).cloned()
    }
}

impl Drop for ShellEnvironment {
    fn drop(&mut self) {
        if let Some(Some(lookup)) = self.lookup.take() {
            lookup.report.stop.store(true, Ordering::Relaxed);
            let _ = lookup.thread.join();
        }
    }
}

fn run(path: &Path, deadline: Instant, stop: &AtomicBool) -> Option<Variables> {
    let mut command = Command::new(path);
    let print = format!("/usr/bin/env -0 >/dev/fd/{REPORT_FD}");
    // A bash login profile may not read ~/.bashrc, which terminals on Linux do.
    let rc = if path.ends_with("bash") {
        format!("{print}; [ -r ~/.bashrc ] && . ~/.bashrc; ")
    } else {
        String::new()
    };
    let script = format!(r"{rc}{print}; printf '\0' >/dev/fd/{REPORT_FD}");
    let (mut reader, writer) = io::pipe().ok()?;
    let writer_fd = writer.as_raw_fd();
    command
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid, dup2 and fcntl are async-signal-safe. The hook does not
    // allocate or acquire locks between fork and exec, and writer outlives spawn.
    unsafe {
        command.pre_exec(move || {
            let inherited = if writer_fd == REPORT_FD {
                libc::fcntl(writer_fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(writer_fd, REPORT_FD)
            };
            if inherited < 0 || libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    drop(writer);
    let output = read_report(&mut reader, deadline, stop);
    // SAFETY: setsid made the unreaped child the leader of its own group.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
    let bytes = output?;
    let mut variables = Variables::new();
    for entry in bytes.split(|&b| b == 0) {
        if let Ok(entry) = std::str::from_utf8(entry)
            && let Some((name, value)) = entry.split_once('=')
            && !value.is_empty()
        {
            // The login profile's value wins over the one ~/.bashrc sets later.
            variables
                .entry(name.to_owned())
                .or_insert_with(|| value.to_owned());
        }
    }
    Some(variables)
}

fn read_report(pipe: &mut PipeReader, deadline: Instant, stop: &AtomicBool) -> Option<Vec<u8>> {
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    while !stop.load(Ordering::Relaxed) {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        // SAFETY: fd describes one live pipe, owned by this thread.
        match unsafe { libc::poll(&mut fd, 1, remaining.as_millis().min(50) as i32) } {
            -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => continue,
            -1 => return None,
            0 => continue,
            _ => {}
        }
        let count = pipe.read(&mut buffer).ok()?;
        if count == 0 {
            return None;
        }
        // An rc file may have left a background process holding the pipe open.
        for &byte in &buffer[..count] {
            if bytes.len() == 4 * 1024 * 1024 {
                return None;
            }
            if byte == 0 && bytes.last() == Some(&0) {
                return Some(bytes);
            }
            bytes.push(byte);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_the_first_usable_value_without_waiting_for_background_child() {
        let home = tempfile::tempdir().unwrap();
        let environment = ShellEnvironment::scripted(
            home.path(),
            r"
            echo KEY=greeting
            sleep 10 &
            printf 'BAD=\377\000EMPTY=\000KEY=a=b\000KEY=later\000\000' >/dev/fd/20
        ",
            Duration::from_secs(1),
        );
        assert_eq!(environment.get("KEY").as_deref(), Some("a=b"));
        assert!(environment.get("EMPTY").is_none());
        assert!(environment.get("BAD").is_none());
        assert_eq!(environment.reported(), Some(true));
    }

    #[test]
    fn late_exports_become_available_after_the_shared_wait() {
        let home = tempfile::tempdir().unwrap();
        let environment = ShellEnvironment::scripted(
            home.path(),
            r#"
            sleep 0.2
            while [ ! -f "$0.ready" ]; do sleep 0.01; done
            printf 'KEY=late\000\000' >/dev/fd/20
            "#,
            Duration::from_millis(50),
        );
        assert_eq!(environment.reported(), None);
        assert!(environment.get("FIRST").is_none());
        assert_eq!(environment.reported(), Some(false));
        // Keep the report pending until all lookups return. Restarting the
        // 50 ms wait on every call would take 2 s, even on an idle runner.
        let start = Instant::now();
        for _ in 0..40 {
            assert!(environment.get("SECOND").is_none());
        }
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(environment.reported(), Some(false));
        fs::write(home.path().join("sh.ready"), []).unwrap();
        let start = Instant::now();
        while environment.get("KEY").is_none() {
            assert!(start.elapsed() < Duration::from_secs(1));
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn dropping_environment_reaps_hung_shell_promptly() {
        let home = tempfile::tempdir().unwrap();
        let environment = ShellEnvironment::scripted(
            home.path(),
            r#"echo $$ > "$0.pid"; exec sleep 10"#,
            Duration::from_millis(50),
        );
        assert!(environment.get("KEY").is_none());
        let started = Instant::now();
        let pid = loop {
            if let Ok(text) = fs::read_to_string(home.path().join("sh.pid"))
                && let Ok(pid) = text.trim().parse::<libc::pid_t>()
            {
                break pid;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "shell did not start"
            );
            thread::sleep(Duration::from_millis(10));
        };
        // SAFETY: signal zero checks that the shell is still running before drop.
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        let start = Instant::now();
        drop(environment);
        assert!(start.elapsed() < Duration::from_secs(2));
        // SAFETY: signal zero only checks whether the recorded child still exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
}
