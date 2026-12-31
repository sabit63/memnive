pub(super) mod mapping;
use super::{
    Error, PlatformPaths, Result, Store, Switch, SwitchError, Value, WorkerSettings, drain,
    finish_switch, launch, remaining, review,
};
use crate::{cli_admin::text, cli_args::Online, cli_setup};
use memnive::{
    DatabaseUpload,
    platform::WorkerLease,
    transfer_ledger::TransferLedger,
    upload::{Destinations, Report, Scope, Upload},
};
use serde_json::json;
use std::io;

pub(super) fn validate(args: &Online) -> Result<()> {
    if !args.upload && !args.no_upload && !args.upload_database && !args.confirm.interactive() {
        return Err(Error::usage(
            "Specify --upload, --upload-database or --no-upload and --yes.",
        ));
    }
    if !args.confirm.interactive() && !args.confirm.yes {
        return Err(Error::usage("Use --yes to confirm the change."));
    }
    Ok(())
}

pub(super) struct Candidates {
    pub local: Vec<Scope>,
    pub upstream: Vec<Scope>,
    pub previous: Option<TransferLedger>,
    pub reason: Option<&'static str>,
}

pub(super) async fn candidates(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    session: &mut Upload<'_>,
) -> io::Result<Candidates> {
    let database = session.database();
    let previous = TransferLedger::existing(paths, database)?;
    let local = session.local(previous.as_ref())?;
    let upstream = session.upstream().await?;
    let history = previous
        .as_ref()
        .map(TransferLedger::has_history)
        .transpose()
        .map_err(io::Error::other)?
        .unwrap_or(false);
    let reason = if history {
        None
    } else if old.upstream_database_id().is_some_and(|id| id != database) {
        Some("The upstream database ID changed")
    } else {
        Some("No transfer history for this upstream database")
    };
    Ok(Candidates {
        local,
        upstream,
        previous,
        reason,
    })
}

pub(super) async fn map_scopes(
    paths: &PlatformPaths,
    session: &mut Upload<'_>,
    previous: Option<TransferLedger>,
    plan: Vec<mapping::Plan<'_>>,
) -> io::Result<(TransferLedger, Destinations)> {
    let database = session.database();
    let ledger = match previous {
        Some(ledger) => ledger,
        None => TransferLedger::open(paths, database)?,
    };
    let mut destinations = Destinations::new();
    for item in plan {
        let local = item.local;
        let id = if let Some(target) = item.target {
            target.scope_id
        } else {
            let main = local
                .log_of
                .map(|id| {
                    ledger
                        .scope(id)
                        .map_err(io::Error::other)?
                        .ok_or_else(|| io::Error::other("Missing main Scope mapping."))
                })
                .transpose()?;
            session.create(local, &item.name, main).await?
        };
        // Existing Scopes retain the server permissions shown during review.
        // A new Scope was created using the local permissions.
        destinations.insert(local.scope_id, item.target.unwrap_or(local).destination(id));
        ledger
            .map_scope(local.scope_id, id)
            .map_err(io::Error::other)?;
    }
    Ok((ledger, destinations))
}

fn upload_conflict(message: String, upload: &Value) -> Error {
    Error {
        issues: vec![
            json!({"severity":"error","category":"CONFLICT","code":"CONFLICT","message":message}),
        ],
        message,
        status: 2,
        data: Box::new(json!({"upload":upload})),
    }
}

async fn upload(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    lease: &WorkerLease,
    args: &Online,
) -> Result<(WorkerSettings, Value)> {
    let mut session = Upload::connect(lease, old).await.map_err(|e| {
        Error::state(format!(
            "Cannot start upload. Registration kept offline: {e}"
        ))
    })?;
    let database = session.database();
    let Candidates {
        local,
        upstream,
        previous,
        reason,
    } = candidates(paths, old, &mut session).await?;
    let count = local.iter().map(|s| s.pending).sum::<usize>();
    eprintln!("{count} local memories to upload.");
    if let Some(reason) = reason {
        eprintln!(
            "{reason}. All local memories are candidates, including memories forgotten upstream."
        );
    }
    let plan = mapping::plan(&local, &upstream, args)?;
    let destinations = plan
        .iter()
        .map(mapping::Plan::description)
        .collect::<Vec<_>>();
    for line in &destinations {
        eprintln!("{line}");
    }
    review(
        args.confirm,
        &format!("Upload {count} memories and switch online? The local database will be kept."),
    )?;
    let current = session.upstream().await?;
    if mapping::target_permissions(&current) != mapping::target_permissions(&upstream) {
        return Err(upload_conflict(
            "Server Scopes changed before upload. No memories saved. Review the upload again."
                .into(),
            &json!({"saved":0}),
        ));
    }
    let mut report = Report::default();
    let (mut ledger, confirmed) = map_scopes(paths, &mut session, previous, plan).await?;
    let result = session
        .send(&mut ledger, &local, &confirmed, &mut report)
        .await;
    let data = json!({
        "candidates":count,"reason":reason,"destinations":destinations,
        "saved":report.saved,"duplicates":report.duplicates,
        "rejected":report.rejected,"reasons":report.reasons
    });
    if report.rejected > 0 {
        eprintln!("{} memories rejected and kept locally.", report.rejected);
        for (reason, n) in &report.reasons {
            eprintln!("{n}: {}", text(reason));
        }
    }
    let interrupted = |e: io::Error| {
        let message = format!(
            "Upload interrupted after {} memories saved. Still offline. Retry memnive remote online --upload: {e}",
            report.saved
        );
        if memnive::Download::upstream_kind(&e) == Some(io::ErrorKind::InvalidInput) {
            return upload_conflict(message, &data);
        }
        let mut failure = Error::state(message);
        failure.data = Box::new(json!({"upload":data}));
        failure
    };
    result.map_err(interrupted)?;
    // Refresh after creating log Scopes so queued Hooks see their new capture epochs.
    let next = old.online(paths).await.map_err(interrupted)?;
    if next.upstream_database_id() != Some(database) {
        return Err(interrupted(io::Error::other(
            "Upstream database changed during upload.",
        )));
    }
    Ok((next, data))
}

async fn upload_database(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    lease: &WorkerLease,
    args: &Online,
    mut plan: DatabaseUpload,
    cancel: memnive_core::Cancel,
) -> Result<(WorkerSettings, Value)> {
    let mut signal = None;
    let outcome = plan
        .upload(lease, |prompt| {
            if !cli_setup::confirm(args.confirm, prompt, false)
                .map_err(|e| io::Error::other(e.message))?
            {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Until the prompt is answered, Ctrl-C must still end the process.
            let flag = cancel.clone();
            signal = Some(tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    flag.cancel();
                }
            }));
            Ok(())
        })
        .await;
    if let Some(signal) = signal {
        signal.abort();
    }
    let database = outcome.map_err(|e| {
        if cancel.is_cancelled() || e.kind() == io::ErrorKind::Interrupted {
            return Error::cancelled();
        }
        Error::state(format!(
            "Database upload interrupted. Still offline. Retry memnive remote online --upload-database: {e}"
        ))
    })?;
    let next = old.online(paths).await.map_err(|e| {
        Error::state(format!(
            "Database restored upstream. Still offline. Retry memnive remote online --upload-database: {e}"
        ))
    })?;
    if next.upstream_database_id() != Some(database) {
        return Err(Error::state(
            "Upstream database changed after restoration. Still offline.",
        ));
    }
    Ok((
        next,
        json!({"databaseId":database,"alreadyRestored":plan.completed}),
    ))
}

pub(super) async fn run(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    mut args: Online,
) -> Result<Value> {
    let store = Store::for_home(&paths.home)?;
    let snapshot = drain(&paths.home, &store).await?;
    let count = remaining(snapshot.pending);
    if !snapshot.pending.empty() {
        return Err(Error::state(format!(
            "Still offline with {count}. Retry memnive remote online after local processing finishes."
        )));
    }
    // Only a notice: the upstream queue repairs damaged records once online.
    let kept = Store::upstream(paths, old)?.pending().unwrap_or_default();
    if !kept.empty() {
        eprintln!(
            "{} kept from the last online session will be sent.",
            remaining(kept)
        );
    }
    let cancel = memnive_core::Cancel::new();
    let plan = if !args.upload && !args.no_upload {
        let plan = DatabaseUpload::plan(paths, old, cancel.clone())
            .await
            .map_err(|e| {
                Error::state(format!(
                    "Cannot check the upstream database. Still offline: {e}"
                ))
            })?;
        if args.upload_database && !plan.completed {
            plan.check_destination().map_err(|e| {
                Error::state(format!(
                    "{e} Use --upload to send missing memories or --no-upload to skip upload."
                ))
            })?;
        }
        if !args.upload_database {
            if plan.completed {
                eprintln!("The previous database upload succeeded.");
            }
            let (prompt, choices): (_, &[&str]) = if plan.check_destination().is_ok() {
                (
                    "Upload missing memories or the entire database? (memories/database/no/cancel)",
                    &["memories", "database", "no", "cancel"],
                )
            } else {
                (
                    "Upload missing memories? (memories/no/cancel)",
                    &["memories", "no", "cancel"],
                )
            };
            match cli_setup::ask(prompt, None, choices)?.as_str() {
                "memories" => args.upload = true,
                "database" => args.upload_database = true,
                "no" => args.no_upload = true,
                _ => return Err(Error::cancelled()),
            }
        }
        args.upload_database.then_some(plan)
    } else {
        None
    };
    let upstream = async || {
        old.online(paths).await.map_err(|e| {
            Error::state(format!(
                "Could not verify the upstream Worker. Registration kept offline. Retry memnive remote online: {e}"
            ))
        })
    };
    if args.no_upload {
        // An unreachable upstream must not interrupt the local Worker.
        upstream().await?;
        review(
            args.confirm,
            "Use the upstream Worker without uploading memories? The local database will be kept.",
        )?;
    }
    let work = async |lease: &WorkerLease| {
        let outcome = if let Some(plan) = plan {
            upload_database(paths, old, lease, &args, plan, cancel).await
        } else if args.upload {
            upload(paths, old, lease, &args).await
        } else {
            // Read the upstream permissions last: queued captures are rebound under them.
            upstream().await.map(|next| (next, Value::Null))
        };
        let forgets = store.pending_forgets().unwrap_or_default();
        if forgets > 0 && (args.upload || (args.upload_database && outcome.is_ok())) {
            eprintln!(
                "{forgets} forget requests arrived during the upload. Their memories may already be upstream. Forget them again after going online."
            );
        }
        outcome.map(|(next, report)| {
            Step::Switch(next, (!report.is_null()).then_some(("upload", report)))
        })
    };
    with_stopped(paths, old, &store, &snapshot, work, |error, _| {
        error.into_cli()
    })
    .await
}

pub(super) enum Step {
    Preview(Value),
    Switch(WorkerSettings, Option<(&'static str, Value)>),
}

pub(super) async fn with_stopped<E: From<Error>>(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    store: &Store,
    snapshot: &Switch,
    work: impl AsyncFnOnce(&WorkerLease) -> std::result::Result<Step, E>,
    failure: impl FnOnce(SwitchError, Option<io::ErrorKind>) -> E,
) -> std::result::Result<Value, E> {
    let (lease, running) = super::stopped_worker(&paths.home).await?;
    match work(&lease).await {
        Ok(Step::Switch(next, report)) => {
            let changed = store.change_destination(old, Some(&next), snapshot, false);
            let kind = changed.as_ref().err().map(io::Error::kind);
            let mut result = finish_switch(paths, Some(&next), Some(lease), changed)
                .await
                .map_err(|e| failure(e, kind))?;
            if let Some((key, value)) = report {
                result[key] = value;
            }
            Ok(result)
        }
        other => {
            if running {
                launch(paths, lease).await?;
            }
            match other? {
                Step::Preview(plan) => Ok(plan),
                Step::Switch(..) => unreachable!(),
            }
        }
    }
}
