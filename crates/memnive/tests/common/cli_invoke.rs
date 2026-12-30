use serde_json::Value;
use std::{
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

pub(super) async fn invoke(home: &Path, args: &[&str], stdin: Option<&Value>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_memnive"))
        .args(args)
        .arg("--home")
        .arg(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("MEMNIVE_PERSONA")
        .env_remove("MEMNIVE_READ_SCOPES")
        .env_remove("MEMNIVE_WRITE_SCOPES")
        .env_remove("MEMNIVE_DEFAULT_SCOPE")
        .env_remove("MEMNIVE_CAPTURE_SCOPE")
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("PATH", home.join("bin"))
        .current_dir(home)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(40), child.wait_with_output())
        .await
        .expect("isolated CLI deadline")
        .unwrap()
}
