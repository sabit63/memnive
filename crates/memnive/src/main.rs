// A closed stdout ends a CLI pipeline. Losing a diagnostic on stderr must
// still allow the command to write its result on stdout.
macro_rules! print {
    ($($arg:tt)*) => { $crate::finish_stdout($crate::terminal_write(std::io::stdout().lock(), format_args!($($arg)*))) };
}
macro_rules! println {
    () => { print!("\n") };
    ($($arg:tt)*) => { print!("{}\n", format_args!($($arg)*)) };
}
macro_rules! eprint {
    ($($arg:tt)*) => { $crate::finish_stderr($crate::terminal_write(std::io::stderr().lock(), format_args!($($arg)*))) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => { eprint!("{}\n", format_args!($($arg)*)) };
}

mod cli_admin;
mod cli_args;
mod cli_config;
#[cfg(feature = "dashboard-http")]
mod cli_dashboard;
mod cli_history;
mod cli_mcp;
mod cli_personal;
mod cli_provider;
mod cli_release;
mod cli_remote;
mod cli_setup;
mod cli_tool;
mod cli_ui;
mod cli_update;
mod cli_worker;
#[cfg(all(test, windows))]
#[path = "../tests/common/windows.rs"]
mod test_private;

use clap::{CommandFactory, Parser, error::ErrorKind};
use cli_args::{Cli, Command, Connect};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitCode,
};

fn terminal_write(mut stream: impl Write, args: std::fmt::Arguments<'_>) -> io::Result<()> {
    stream.write_fmt(args)?;
    stream.flush()
}

fn finish_stdout(result: io::Result<()>) {
    finish_stdout_with_status(result, 0);
}

fn finish_stdout_with_status(result: io::Result<()>, status: u8) {
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    {
        std::process::exit(status.into());
    }
    finish_stderr(result);
}

fn finish_stderr(result: io::Result<()>) {
    if let Err(error) = result
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = writeln!(io::stderr().lock(), "memnive: {error}");
        std::process::exit(70);
    }
}

#[cfg(windows)]
fn private_host_pipes() -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    // Every CLI entry point, including runtime -> CLI -> Worker, must keep the
    // host's pipes private. Explicit child stdio is still configured by Command.
    for handle in [
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // SAFETY: these are live standard handles owned by this CLI.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(status) => status,
        Err(error) => {
            let io_error = match error.downcast_ref::<memnive::RuntimeError>() {
                Some(memnive::RuntimeError::Io(error)) => Some(error),
                _ => error.downcast_ref::<io::Error>(),
            };
            if let Some(status) = io_error.and_then(report_worker_access_denied) {
                return ExitCode::from(status);
            }
            eprintln!("memnive: {error}");
            ExitCode::from(1)
        }
    }
}

// Servers and `tool` reserve stdout for their own protocols.
fn report_worker_access_denied(error: &io::Error) -> Option<u8> {
    let denied = cli_setup::Error::worker_access_denied(error)?;
    eprintln!(
        "memnive: {}: {}",
        cli_setup::WORKER_ACCESS_DENIED,
        denied.message
    );
    Some(denied.status)
}

async fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    #[cfg(windows)]
    private_host_pipes()?;
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() == 1 {
        finish_stdout(Cli::command().print_long_help());
        println!();
        return Ok(ExitCode::from(if io::stdin().is_terminal() {
            0
        } else {
            cli_setup::Error::usage("A command is required.").status
        }));
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(error) => return Ok(ExitCode::from(parse_failure(&args, &error)?)),
    };
    match cli.command {
        Command::Completion { shell } => {
            finish_stdout(cli_args::completion(shell, &mut io::stdout().lock()));
            Ok(ExitCode::SUCCESS)
        }
        Command::Help { commands } => match cli_args::help(&commands) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(error) => Ok(ExitCode::from(parse_failure(&args, &error)?)),
        },
        Command::Probe => {
            probe();
            Ok(ExitCode::SUCCESS)
        }
        Command::Connect(Connect::PrintConfig { agent }) => {
            cli_mcp::print_config(agent)?;
            Ok(ExitCode::SUCCESS)
        }
        command => {
            #[cfg(unix)]
            let explicit = cli.home.is_some();
            let home = match cli.home.map_or_else(cli_args::default_home, Ok) {
                Ok(home) => home,
                Err(error) => return Ok(ExitCode::from(home_failure(&args, &command, error)?)),
            };
            // install --data-home resolves its own paths: the default ones may be unusable.
            let data_home = matches!(&command, Command::Setup(cli_args::Setup::Install(options)) if options.data_home.is_some());
            #[cfg(unix)]
            let repaired = if !data_home
                && matches!(
                    command,
                    Command::Setup(_)
                        | Command::UninstallHandoff(_)
                        | Command::InstallRuntime(_)
                        | Command::Update(cli_args::Update { rollback: true, .. })
                )
                && !args.iter().skip(1).any(|arg| arg == "--dry-run")
            {
                memnive::host_setup::prepare_existing_settings(&home)
            } else {
                Ok(())
            };
            #[cfg(windows)]
            let repaired = io::Result::Ok(());
            if !data_home
                && let Err(error) =
                    repaired.and_then(|()| memnive::platform::PlatformPaths::for_home(&home))
            {
                #[cfg(unix)]
                if explicit
                    && socket_path_error(&error).is_some()
                    && !matches!(command, Command::Hook(_) | Command::Tool(_))
                {
                    return Ok(ExitCode::from(cli_admin::argument_failure(
                        &cli_args::recognized_command(&args),
                        &uuid::Uuid::now_v7().to_string(),
                        &cli_setup::Error::usage(error.to_string()),
                        args.iter().any(|arg| arg == "--json"),
                    )));
                }
                return Ok(ExitCode::from(home_failure(&args, &command, error)?));
            }
            dispatch(&home, command).await.map(ExitCode::from)
        }
    }
}

fn parse_failure(args: &[OsString], error: &clap::Error) -> io::Result<u8> {
    match error.kind() {
        ErrorKind::DisplayHelp => {
            finish_stdout(error.print());
            Ok(0)
        }
        ErrorKind::DisplayVersion => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        _ => {
            if args.get(1).is_some_and(|arg| arg == "__hook") {
                return Ok(cli_personal::print_hook(&serde_json::json!({})));
            }
            let usage = cli_setup::Error::usage("Invalid command arguments.");
            let command = cli_args::recognized_command(args);
            if matches!(command.as_str(), "tool list" | "tool call") {
                return Ok(cli_tool::argument_failure(&command, error));
            }
            if command != "tool" && args.iter().skip(1).any(|arg| arg == "--json") {
                Ok(cli_admin::argument_failure(
                    &command,
                    &uuid::Uuid::now_v7().to_string(),
                    &usage,
                    true,
                ))
            } else {
                finish_stderr(error.print());
                Ok(usage.status)
            }
        }
    }
}

#[cfg(unix)]
fn socket_path_error(error: &io::Error) -> Option<&memnive::platform::SocketPathTooLong> {
    error.get_ref()?.downcast_ref()
}

fn home_failure(args: &[OsString], command: &Command, error: io::Error) -> io::Result<u8> {
    if matches!(
        command,
        Command::Serve(_) | Command::Dashboard(_) | Command::RunWorker(_)
    ) {
        return Err(error);
    }
    #[cfg(unix)]
    if matches!(command, Command::LaunchWorker(_)) {
        return Err(error);
    }
    if let Command::Tool(tool) = command {
        return Ok(cli_tool::home_failure(tool));
    }
    if matches!(command, Command::Hook(_)) {
        return Ok(cli_personal::print_hook(&serde_json::json!({})));
    }
    if matches!(
        error.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData
    ) {
        let error = cli_setup::Error::from(error);
        if !args.iter().skip(1).any(|arg| arg == "--json") {
            eprintln!("memnive: {}", error.message);
            return Ok(error.status);
        }
        return Ok(cli_setup::finish(
            &cli_args::recognized_command(args),
            cli_args::Confirm {
                yes: false,
                json: true,
            },
            Err(error),
        ));
    }
    if matches!(
        command,
        Command::Status(_)
            | Command::History(_)
            | Command::Provider(_)
            | Command::Admin(_)
            | Command::Config(_)
            | Command::Connect(_)
            | Command::Worker(_)
    ) {
        if args.iter().skip(1).any(|arg| arg == "--json") {
            cli_admin::failure(
                &cli_args::recognized_command(args),
                &uuid::Uuid::now_v7().to_string(),
                "FAILED_PRECONDITION",
                "FAILED_PRECONDITION",
                "Home directory unavailable",
                true,
            );
        } else {
            eprintln!("Home directory unavailable");
        }
        return Ok(2);
    }
    Ok(cli_setup::finish(
        &cli_args::recognized_command(args),
        cli_args::Confirm {
            yes: false,
            json: args.iter().skip(1).any(|arg| arg == "--json"),
        },
        Err(error.into()),
    ))
}

async fn dispatch(home: &Path, command: Command) -> Result<u8, Box<dyn std::error::Error>> {
    use cli_admin::{invocation, run};
    use std::ops::ControlFlow;
    Ok(match command {
        Command::Setup(action) => cli_setup::run(home, action).await,
        Command::Update(args) => cli_update::run(home, args).await,
        Command::Config(options) => cli_config::run(home, options).await,
        Command::Serve(args) => {
            cli_mcp::run(home, args).await?;
            0
        }
        Command::Tool(args) => cli_tool::run(home, args).await,
        Command::Status(args) => run(invocation::status(home, args)).await,
        Command::Dashboard(args) => {
            #[cfg(feature = "dashboard-http")]
            {
                cli_dashboard::run(home, args).await?;
                0
            }
            #[cfg(not(feature = "dashboard-http"))]
            {
                let _ = (args.http, args.port);
                cli_setup::finish(
                    "dashboard",
                    cli_args::Confirm {
                        yes: false,
                        json: false,
                    },
                    Err(cli_setup::Error::usage(
                        "Unsupported command; run memnive --help.",
                    )),
                )
            }
        }
        Command::Connect(action) => match invocation::connect(home, action) {
            ControlFlow::Continue(invocation) => run(invocation).await,
            ControlFlow::Break(status) => status,
        },
        Command::Remote(action) => cli_remote::run(home, action).await,
        Command::DashboardRemote {
            operation,
            port,
            expected,
        } => {
            cli_remote::dashboard::run(
                home,
                &operation,
                port.map(std::num::NonZeroU16::get),
                expected.as_deref(),
            )
            .await
        }
        Command::Worker(action) => run(invocation::worker(home, action)).await,
        Command::Admin(action) => run(invocation::admin(home, action)).await,
        Command::Provider(action) => match invocation::provider(home, action).await {
            ControlFlow::Continue(invocation) => run(invocation).await,
            ControlFlow::Break(status) => status,
        },
        Command::History(action) => match invocation::history(home, action).await {
            ControlFlow::Continue(invocation) => run(invocation).await,
            ControlFlow::Break(status) => status,
        },
        Command::InstallRuntime(args) => {
            cli_release::run(home, cli_release::Runtime::Install(args)).await
        }
        Command::Hook(args) => cli_personal::run_hook(home, args).await,
        Command::RunWorker(args) => {
            cli_worker::run(home, args).await?;
            0
        }
        #[cfg(unix)]
        Command::LaunchWorker(args) => {
            cli_worker::launch_detached(home, args)?;
            0
        }
        Command::UninstallHandoff(args) => {
            cli_setup::run_uninstall(home, args.uninstall, Some(args.review)).await
        }
        Command::Completion { .. } | Command::Help { .. } | Command::Probe => {
            unreachable!("handled before home resolution")
        }
    })
}

fn probe() {
    let capabilities = serde_json::json!({
        "dashboardHttp": cfg!(feature = "dashboard-http"),
        "debugAssertions": cfg!(debug_assertions),
    });
    #[cfg(feature = "dashboard-assets")]
    let capabilities = {
        let mut capabilities = capabilities;
        capabilities["dashboardAssets"] = memnive::dashboard_assets::ASSETS
            .iter()
            .map(|asset| {
                serde_json::json!({
                    "path": asset.path,
                    "bytes": asset.bytes.len(),
                    "sha256": memnive::encoding::sha256_hex(asset.bytes),
                })
            })
            .collect();
        capabilities
    };
    println!("{capabilities}");
}
fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        Ok(async move {
            tokio::select! { _ = terminate.recv() => {}, _ = interrupt.recv() => {} }
        })
    }
    #[cfg(windows)]
    {
        let mut interrupt = tokio::signal::windows::ctrl_c()?;
        Ok(async move {
            interrupt.recv().await;
        })
    }
}
