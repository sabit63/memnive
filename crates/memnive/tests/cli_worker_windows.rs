#![cfg(all(feature = "cli", windows))]
//! A Worker started by the CLI holds no handle of the process that started it.
use std::{
    io::Read,
    os::windows::io::AsRawHandle,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

fn memnive(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_memnive"));
    command
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("NODE_ENV", "test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn set_inherit(handle: &impl AsRawHandle, inherit: bool) {
    let flag = if inherit { HANDLE_FLAG_INHERIT } else { 0 };
    assert_ne!(
        // SAFETY: the caller owns this live handle.
        unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, flag) },
        0
    );
}

#[test]
fn a_started_worker_does_not_keep_the_starters_inherited_pipe_open() {
    let home = tempfile::tempdir().unwrap();
    // The Worker starts only in a home that setup initialized.
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let (mut reader, writer) = std::io::pipe().unwrap();
    // Like a pipe that a hook's own launcher passed down: inheritable, but
    // not one of the standard handles. It is inheritable only while the CLI
    // starts, so children of other tests running in parallel do not get it.
    set_inherit(&writer, true);
    // `connect ls` needs the Worker, so it starts one, which then stays up
    // for its idle timeout after the CLI exits.
    let child = memnive(home.path())
        .args(["connect", "ls", "--json"])
        .env("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS", "15000")
        .spawn();
    set_inherit(&writer, false);
    let listed = child.unwrap().wait_with_output().unwrap();
    drop(writer);
    let closed = Instant::now();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut rest = Vec::new();
        let _ = reader.read_to_end(&mut rest);
        let _ = send.send(());
    });
    // The CLI has exited and the test closed its own end, so only the Worker
    // could still hold the pipe.
    let eof = receive.recv_timeout(Duration::from_secs(5));
    let stopped = memnive(home.path())
        .args(["worker", "stop", "--yes"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    assert!(
        eof.is_ok(),
        "the pipe stayed open {:?} after the CLI exited",
        closed.elapsed()
    );
    assert!(stopped.status.success(), "{stopped:?}");
}
