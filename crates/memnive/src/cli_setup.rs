//! Setup command dispatch and shared prompts, diagnostics and output.
mod directory;
mod directory_hosts;
mod install;
mod persona;
mod uninstall;
mod worker;

pub(super) use directory::create_log_scope;
pub(super) use uninstall::run_uninstall;
pub(super) use worker::{
    acquire_worker_lease, existing_admin, list_scopes, request, request_on, scopes, stop_worker,
    stopped_worker, wait_for_worker_exit, worker_process, worker_status_reply,
};

use crate::{
    cli_admin,
    cli_args::{Confirm, Setup},
    cli_ui,
};
use memnive::{host_setup, platform::WorkerAccessDenied, process_environment::InvalidEnvironment};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal, Write},
    path::Path,
};
use uuid::Uuid;

impl Confirm {
    pub(super) fn interactive(self) -> bool {
        !self.json && !self.yes && io::stdin().is_terminal() && io::stderr().is_terminal()
    }
}

pub(super) const WORKER_ACCESS_DENIED: &str = "WORKER_ACCESS_DENIED";

#[derive(Debug)]
pub(super) struct Error {
    pub message: String,
    pub status: u8,
    pub issues: Vec<Value>,
    pub data: Box<Value>,
}
impl Error {
    pub fn cancelled() -> Self {
        Self {
            message: "Cancelled. Completed steps are retained.".into(),
            status: 130,
            issues: vec![],
            data: Box::new(Value::Null),
        }
    }

    pub fn state(message: impl Into<String>) -> Self {
        Self::precondition("FAILED_PRECONDITION", message.into())
    }

    pub(super) fn worker_access_denied(error: &io::Error) -> Option<Self> {
        let operation = match WorkerAccessDenied::from_io(error)? {
            WorkerAccessDenied::Lock(_) => "acquiring the local Worker lock",
            WorkerAccessDenied::Connect(_) => "connecting to the local Worker",
        };
        Some(Self::precondition(
            WORKER_ACCESS_DENIED,
            format!(
                "Permission was denied while {operation}. Check file permissions or, if running in a sandbox, request approval to run this command outside it."
            ),
        ))
    }

    fn precondition(code: &str, message: String) -> Self {
        Self {
            issues: vec![
                json!({"severity":"error","category":"FAILED_PRECONDITION","code":code,"message":message}),
            ],
            message,
            status: 78,
            data: Box::new(Value::Null),
        }
    }

    fn with_remediation(mut self, command: &str) -> Self {
        if self.issues.is_empty() {
            self.issues.push(json!({"severity":"error","code":"INVALID_ARGUMENT","category":"INVALID_ARGUMENT","message":self.message}));
        }
        self.issues[0]["remediationCommand"] = json!(command);
        self
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status: 64,
            issues: vec![],
            data: Box::new(Value::Null),
        }
    }
}
impl From<InvalidEnvironment> for Error {
    fn from(error: InvalidEnvironment) -> Self {
        let message = error.to_string();
        Self {
            issues: vec![json!({
                "severity": "error",
                "code": InvalidEnvironment::REASON,
                "category": "FAILED_PRECONDITION",
                "message": message
            })],
            message,
            status: 78,
            data: Box::new(Value::Null),
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if let Some(error) = Self::worker_access_denied(&e) {
            return error;
        }
        let e = match e.downcast::<InvalidEnvironment>() {
            Ok(error) => return error.into(),
            Err(e) => e,
        };
        if let Some(error) = e
            .get_ref()
            .and_then(|e| e.downcast_ref::<host_setup::InvalidConfiguration>())
        {
            return Self {
                message: e.to_string(),
                status: 78,
                data: Box::new(
                    json!({"code":"CONFIG_INVALID","file":error.file,"issues":error.issues,"nextSteps":["memnive help config"]}),
                ),
                issues: vec![
                    json!({"severity":"error","code":"INTEGRITY_ERROR","category":"INTEGRITY_ERROR","message":"The configuration file is invalid. Review the listed fields; no values are included and no changes were made."}),
                ],
            };
        }
        if e.get_ref().is_some_and(
            <dyn std::error::Error + std::marker::Send + std::marker::Sync + 'static>::is::<
                host_setup::NotInitialized,
            >,
        ) {
            return Self {
                message: e.to_string(),
                status: 2,
                data: Box::new(Value::Null),
                issues: vec![
                    json!({"severity":"error","code":"DATABASE_NOT_INITIALIZED","category":"FAILED_PRECONDITION","message":"Memnive has not been initialized."}),
                ],
            };
        }
        if e.get_ref().is_some_and(
            <dyn std::error::Error + std::marker::Send + std::marker::Sync + 'static>::is::<
                host_setup::ProtectionKeyUnavailable,
            >,
        ) {
            return Self {
                message: e.to_string(),
                status: 75,
                data: Box::new(Value::Null),
                issues: vec![
                    json!({"severity":"error","code":"REDACTION_KEY_UNAVAILABLE","category":"FAILED_PRECONDITION","message":"The memory protection key is unavailable.","details":{"redactionVersion":1}}),
                ],
            };
        }
        if matches!(
            e.kind(),
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData
        ) {
            return Self::state(e.to_string());
        }
        Self {
            message: e.to_string(),
            status: 70,
            issues: vec![],
            data: Box::new(Value::Null),
        }
    }
}
impl From<memnive::RuntimeError> for Error {
    fn from(error: memnive::RuntimeError) -> Self {
        if let memnive::RuntimeError::Io(e) = &error
            && let Some(denied) = Self::worker_access_denied(e)
        {
            return denied;
        }
        Self {
            message: "Local state failed validation; no requested change was applied.".into(),
            status: 70,
            issues: vec![],
            data: Box::new(Value::Null),
        }
    }
}
pub(super) type Result<T> = std::result::Result<T, Error>;

fn integration_error(envelope: &Value) -> Error {
    worker::request_result("admin.integration.update", &json!({"result":envelope}))
        .expect_err("integration error envelope")
}

fn integration_readiness(
    home: &Path,
    record: &Value,
    environment: &BTreeMap<String, String>,
) -> Result<()> {
    host_setup::ready_integration(home, record, environment)
        .map_err(|error| integration_error(&error))
}

pub(super) fn check_integration_recorded_paths(
    home: &Path,
    record: &Value,
    environment: &BTreeMap<String, String>,
) -> Result<()> {
    if let Some(error) = host_setup::integration_recorded_path_error(home, record, environment) {
        return Err(integration_error(&error));
    }
    Ok(())
}
pub(super) fn ask(prompt: &str, fallback: Option<&str>, choices: &[&str]) -> Result<String> {
    if cli_ui::enabled() {
        return if choices.is_empty() {
            cli_ui::input(prompt, fallback).map(|value| value.trim().to_owned())
        } else {
            cli_ui::select(
                prompt,
                &choices
                    .iter()
                    .map(|s| (s.to_string(), s.to_string(), String::new()))
                    .collect::<Vec<_>>(),
                fallback.map(str::to_owned),
            )
        };
    }
    loop {
        eprint!(
            "{}{}: ",
            cli_admin::text(prompt),
            fallback.map_or_default(|s| format!(" [{}]", cli_admin::text(s)))
        );
        io::stderr().flush()?;
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer)? == 0 {
            return Err(Error::cancelled());
        }
        let answer = answer.trim();
        let answer = if answer.is_empty() {
            fallback.unwrap_or("")
        } else {
            answer
        };
        if choices.is_empty() || choices.contains(&answer) {
            return Ok(answer.into());
        }
        eprintln!("Choose {}.", choices.join(" / "));
    }
}
pub(super) fn confirm(options: Confirm, prompt: &str, default: bool) -> Result<bool> {
    if options.yes {
        return Ok(true);
    }
    if !options.interactive() {
        return Err(Error::usage(
            "Review with --dry-run; use --yes to apply without a terminal.",
        ));
    }
    if cli_ui::enabled() {
        return cli_ui::confirm(prompt, default);
    }
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    let answer = ask(&format!("{prompt} {suffix}"), None, &[])?;
    Ok(if answer.is_empty() {
        default
    } else {
        cli_admin::affirmative(&answer)
    })
}
pub(super) fn finish(command: &str, mode: Confirm, result: Result<Value>) -> u8 {
    finish_with_warnings(command, mode, result, Vec::new())
}

pub(super) fn finish_with_warnings(
    command: &str,
    mode: Confirm,
    result: Result<Value>,
    warnings: Vec<Value>,
) -> u8 {
    let id = Uuid::now_v7().to_string();
    let json = mode.json;
    match result {
        Ok(data) => {
            let failed = data.get("error").is_some();
            let status = if data["outcome"] == "cancelled" {
                130
            } else {
                u8::from(failed)
            };
            let mut issues = warnings;
            if failed {
                issues.insert(0,
                    json!({"severity":"error","category":"FAILED_PRECONDITION","code":"FAILED_PRECONDITION","message":data["error"].as_str().unwrap_or("Provider configuration could not complete.")}),
                );
            }
            if cli_ui::interactive(mode) {
                cli_ui::finish(command, &data, &issues, failed);
                return status;
            }
            match (command, json, data["outcome"].as_str()) {
                ("uninstall", false, Some("planned")) => println!("Preview only."),
                ("uninstall", false, Some("applied")) if issues.is_empty() => {}
                ("uninstall" | "provider add", false, Some("cancelled")) => {
                    println!("{}", cli_ui::CANCELLED_UNCHANGED);
                }
                _ => cli_admin::output(
                    command,
                    &id,
                    &data,
                    &issues,
                    json,
                    if failed { "error" } else { "ok" },
                ),
            }
            status
        }
        Err(e) if e.status == 130 => {
            if cli_ui::interactive(mode) {
                let _ = cliclack::outro_cancel(cli_ui::cancellation(command));
            }
            e.status
        }
        Err(e) if cli_ui::interactive(mode) => {
            let mut issues = if e.issues.is_empty() {
                vec![json!({"message":e.message})]
            } else {
                e.issues
            };
            issues.extend(warnings);
            cli_ui::finish(command, &e.data, &issues, true);
            e.status
        }
        Err(e) if e.status == 64 => cli_admin::argument_failure(command, &id, &e, json),
        Err(e) => {
            let mut issues = if e.issues.is_empty() {
                vec![
                    json!({"severity":"error","category":"INTERNAL","code":"INTERNAL","message":e.message}),
                ]
            } else {
                e.issues
            };
            issues.extend(warnings);
            cli_admin::output(command, &id, &e.data, &issues, json, "error");
            e.status
        }
    }
}
pub(super) async fn run(home: &Path, action: Setup) -> u8 {
    match action {
        Setup::Install(options) if options.refresh => {
            match install::refresh_integrations(home, &options).await {
                Ok((data, issues)) => {
                    cli_admin::output(
                        "install",
                        &Uuid::now_v7().to_string(),
                        &data,
                        &issues,
                        options.confirm.json,
                        if options.dry_run { "planned" } else { "ok" },
                    );
                    0
                }
                Err(error) => finish("install", options.confirm, Err(error)),
            }
        }
        Setup::Install(options) => {
            let mode = options.confirm;
            let mut warnings = Vec::new();
            let mut result = match cli_ui::start("install", mode) {
                Ok(()) => install::install(home, &options, &mut warnings).await,
                Err(error) => Err(error),
            };
            if options.dry_run
                && mode.json
                && let Ok(plan) = &mut result
            {
                if !warnings.is_empty() {
                    plan["issues"] = json!(warnings);
                }
                println!("{plan}");
                return 0;
            }
            finish_with_warnings("install", mode, result, warnings)
        }
        Setup::Init(options) => {
            directory::run_directory(home, Some(options.access), options.change).await
        }
        Setup::Uninit(change) => directory::run_directory(home, None, change).await,
        Setup::Persona(action) => persona::run(home, action).await,
        Setup::Uninstall(options) => run_uninstall(home, options, None).await,
    }
}

fn unique_names<'a>(text: &'a str, invalid: &'static str) -> Result<Vec<&'a str>> {
    let mut seen = std::collections::BTreeSet::new();
    let names: Vec<_> = text.split(',').map(str::trim).collect();
    if names
        .iter()
        .any(|&name| name.is_empty() || !seen.insert(name))
    {
        return Err(Error::usage(invalid));
    }
    Ok(names)
}

fn friendly_locators(value: &mut Value) {
    match value {
        Value::String(text) if text == "claude-mcp:user:memnive" => {
            *text = "Claude Code user MCP server \"memnive\"".into();
        }
        Value::Array(items) => items.iter_mut().for_each(friendly_locators),
        Value::Object(fields) => fields.values_mut().for_each(friendly_locators),
        _ => (),
    }
}
