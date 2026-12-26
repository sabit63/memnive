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
                drop(parent_pipe);
                match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
                    Ok(status) => { status?; }
                    Err(_) => child.kill().await?,
                }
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
        _ = &mut signal => {},
        result = server.wait_until_closed() => result?,
    }
    server.shutdown().await?;
    Ok(())
}
