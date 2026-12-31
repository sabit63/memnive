use super::{CANCEL, CHANGED, Failure, Result, progress, transfer_error, upstream};
use crate::cli_remote::{
    Store, Switch, SwitchError, WorkerSettings,
    online::{self, Candidates, Step, mapping},
};
use memnive::{
    DatabaseUpload, TransferProgress,
    encoding::sha256_hex,
    platform::{PlatformPaths, WorkerLease},
    upload::{Report, Upload},
};
use memnive_core::Cancel;
use serde_json::{Value, json};
use std::{cell::Cell, io::ErrorKind};
use uuid::Uuid;

pub(super) struct Request<'a> {
    pub paths: &'a PlatformPaths,
    pub old: &'a WorkerSettings,
    pub expected: Option<&'a str>,
    pub key: String,
    pub plan: Value,
    pub cancel: Cancel,
    pub memories: bool,
    pub input: Option<Value>,
}

fn pending(sent: bool) -> Failure {
    Failure(if sent { "FORGET_PENDING" } else { "PENDING" })
}

impl Request<'_> {
    pub async fn run(
        mut self,
        store: &Store,
        snapshot: &Switch,
        mut database: DatabaseUpload,
    ) -> Result<Value> {
        if !self.memories && self.plan["databaseAllowed"] != true {
            return Err(CHANGED);
        }
        if self
            .expected
            .is_some_and(|expected| !expected.starts_with(&self.key))
        {
            return Err(CHANGED);
        }
        self.check_cancel()?;
        let sent = Cell::new(false);
        online::with_stopped(
            self.paths,
            self.old,
            store,
            snapshot,
            async |lease| {
                let outcome = if self.memories {
                    let id = database.database();
                    drop(database);
                    self.send_memories(lease, id, &sent).await
                } else {
                    let result = self.send_database(lease, &mut database).await;
                    sent.set(database.completed || database.restore_requested());
                    drop(database);
                    result
                };
                if self.expected.is_some() && store.pending_forgets()? > 0 {
                    return Err(pending(sent.get()));
                }
                self.check_cancel()?;
                let step = outcome?;
                if matches!(step, Step::Switch(..)) {
                    progress(TransferProgress::Switching);
                }
                Ok(step)
            },
            |e, kind| match (e, kind) {
                (SwitchError::NotStarted(_), _) => Failure("WORKER_NOT_STARTED"),
                (SwitchError::Failed(_), Some(ErrorKind::WouldBlock)) => pending(sent.get()),
                (SwitchError::Failed(_), Some(ErrorKind::StorageFull)) => Failure("NO_SPACE"),
                (SwitchError::Failed(e), _) => e.into(),
            },
        )
        .await
    }

    fn check_cancel(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(CANCEL)
        } else {
            Ok(())
        }
    }

    fn review(&self, decision: &Value) -> Result<Option<Step>> {
        let key = format!("{}.{}", self.key, sha256_hex(decision.to_string()));
        match self.expected {
            None => Ok(Some(Step::Preview(
                json!({"plan":self.plan,"expected":key}),
            ))),
            Some(expected) if expected == key => {
                self.check_cancel()?;
                Ok(None)
            }
            Some(_) => Err(CHANGED),
        }
    }

    async fn switch(&self, database: Uuid, rejected: Value) -> Result<Step> {
        self.check_cancel()?;
        let next = self
            .old
            .online(self.paths)
            .await
            .map_err(|e| upstream(&e))?;
        if next.upstream_database_id() != Some(database) {
            return Err(CHANGED);
        }
        Ok(Step::Switch(
            next,
            (!rejected.is_null()).then_some(("rejected", rejected)),
        ))
    }

    async fn send_memories(
        &mut self,
        lease: &WorkerLease,
        database: Uuid,
        sent: &Cell<bool>,
    ) -> Result<Step> {
        let mut session = Upload::preview(lease, self.old, self.cancel.clone())
            .await
            .map_err(transfer_error)?;
        if session.database() != database {
            return Err(CHANGED);
        }
        let Candidates {
            local,
            upstream,
            previous,
            reason,
        } = online::candidates(self.paths, self.old, &mut session)
            .await
            .map_err(transfer_error)?;
        let (details, decision) =
            mapping::preview(&local, &upstream, reason.is_some()).map_err(|_| CHANGED)?;
        self.plan["memories"] = details;
        if let Some(plan) = self.review(&decision)? {
            return Ok(plan);
        }
        let plan = mapping::selected(&local, &upstream, self.input.as_ref().ok_or(CHANGED)?)
            .map_err(|error| match error {
                mapping::SelectionError::Invalid => CHANGED,
                mapping::SelectionError::Unusable => Failure("DESTINATION_UNUSABLE"),
            })?;
        let (mut ledger, confirmed) = online::map_scopes(self.paths, &mut session, previous, plan)
            .await
            .map_err(transfer_error)?;
        session.set_progress(progress);
        let mut report = Report::default();
        let result = session
            .send(&mut ledger, &local, &confirmed, &mut report)
            .await;
        sent.set(report.may_have_sent);
        result.map_err(transfer_error)?;
        let rejected = if report.rejected == 0 {
            Value::Null
        } else {
            Value::Array(
                report
                    .reasons
                    .into_iter()
                    .map(|(reason, count)| json!({"reason":reason,"count":count}))
                    .collect(),
            )
        };
        self.switch(database, rejected).await
    }

    async fn send_database(
        &mut self,
        lease: &WorkerLease,
        database: &mut DatabaseUpload,
    ) -> Result<Step> {
        let details = database.preview(lease).await.map_err(transfer_error)?;
        // Counts may grow while the user reviews the destination and permissions.
        let decision = json!([details["restored"], details["vectors"], details["scopes"]]);
        self.plan["database"] = details;
        if let Some(plan) = self.review(&decision)? {
            return Ok(plan);
        }
        database.set_progress(progress);
        let id = if database.completed {
            database.database()
        } else {
            database
                .upload(lease, |_| Ok(()))
                .await
                .map_err(transfer_error)?
        };
        self.switch(id, Value::Null).await
    }
}
