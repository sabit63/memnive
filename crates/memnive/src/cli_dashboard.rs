use super::cli_args::Dashboard;
use memnive::{
    dashboard::{DashboardOptions, DashboardServer},
    platform::PlatformPaths,
};
use std::{io::Write, path::Path};

pub(super) async fn run(home: &Path, args: Dashboard) -> Result<(), Box<dyn std::error::Error>> {
    let paths = PlatformPaths::for_home(home)?;
    let options = DashboardOptions {
        port: args.port.unwrap_or(0),
        ..DashboardOptions::default()
    };
    let signal = super::shutdown_signal()?;
    tokio::pin!(signal);
    if !args.http {
        let executable = std::env::current_exe()?;
        let desktop = executable.with_file_name(memnive::release::desktop_executable());
        if !desktop.is_file() {
            return Err(format!(
                "Memnive Desktop was not found at {}. Reinstall with the local installer to include the desktop Dashboard.",
                desktop.display()
            ).into());
        }
        let home = &paths.home;
        let _startup =
            memnive::dashboard_client::SystemConnection::connect(paths.clone(), executable).await?;
        let mut command = tokio::process::Command::new(desktop);
        command
            .arg("--home")
            .arg(home)
            .env("MEMNIVE_DESKTOP_PARENT_PIPE", "1")
            .stdin(std::process::Stdio::piped());
        // A terminal Ctrl-C must reach the CLI first so Desktop can clean up.
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        let mut child = command.kill_on_drop(true).spawn()?;
        // Keep the shutdown pipe open across Child::wait, which closes stdin.
        let parent_pipe = child.stdin.take();
        tokio::select! {
            _ = &mut signal => {
                // The handlers stay installed, so this hears only a later signal.
                let again = super::shutdown_signal()?;
                stop_desktop(&mut child, parent_pipe, again).await?;
            },
            status = child.wait() => {
                let status = status?;
                if !status.success() {
                    return Err(format!("Memnive Desktop exited with {status}").into());
                }
            }
        }
        return Ok(());
    }
    let mut server = tokio::select! {
        biased;
        _ = &mut signal => return Ok(()),
        server = DashboardServer::connect_worker(options, paths) => server?,
    };
    println!("Dashboard listening at {}", server.launch_url());
    std::io::stdout().flush()?;
    tokio::select! {
        _ = &mut signal => {
            // The handlers stay installed, so this hears only a later signal.
            let again = super::shutdown_signal()?;
            stop_server(&mut server, again).await?;
        },
        result = server.wait_until_closed() => result?,
    }
    Ok(())
}

/// Stops the server and waits for it without a deadline: it first ends the
/// writes that must not be left half done. Only `force` ends the wait. The
/// process then exits, which asks the Worker to cancel them.
async fn stop_server(
    server: &mut DashboardServer,
    force: impl Future<Output = ()>,
) -> std::io::Result<()> {
    if server.has_protected_writes() {
        eprintln!("Waiting for running writes to finish. Press Ctrl-C again to stop now.");
    }
    tokio::select! {
        result = server.shutdown() => result,
        () = force => Ok(()),
    }
}

/// Closes the pipe, which asks Desktop to exit, and waits for it without a
/// deadline: it first ends the writes that must not be left half done. Only
/// `force` kills it.
async fn stop_desktop(
    child: &mut tokio::process::Child,
    parent_pipe: Option<tokio::process::ChildStdin>,
    force: impl Future<Output = ()>,
) -> std::io::Result<()> {
    drop(parent_pipe);
    eprintln!("Waiting for Memnive Desktop to finish. Press Ctrl-C again to stop it now.");
    tokio::select! {
        status = child.wait() => status.map(drop),
        () = force => child.kill().await,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::stop_desktop;
    use std::{future, process::Stdio};

    fn desktop(script: &str, argument: &std::path::Path) -> tokio::process::Child {
        tokio::process::Command::new("/bin/sh")
            .args(["-c", script])
            .arg(argument)
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn a_shutdown_waits_for_desktop_until_a_second_signal_kills_it() {
        let home = tempfile::tempdir().unwrap();
        let finished = home.path().join("finished");
        // Like Desktop, this exits only once its pipe closes and its write ends.
        let mut child = desktop("cat >/dev/null; sleep 0.3; : >\"$0\"", &finished);
        let parent_pipe = child.stdin.take();
        assert!(parent_pipe.is_some());
        stop_desktop(&mut child, parent_pipe, future::pending())
            .await
            .unwrap();
        assert!(finished.exists());
        assert!(child.try_wait().unwrap().unwrap().success());

        // One that does not end is left running until the second signal.
        let mut child = desktop("exec sleep 600", &finished);
        let parent_pipe = child.stdin.take();
        stop_desktop(&mut child, parent_pipe, future::ready(()))
            .await
            .unwrap();
        assert!(!child.try_wait().unwrap().unwrap().success());
    }
}
