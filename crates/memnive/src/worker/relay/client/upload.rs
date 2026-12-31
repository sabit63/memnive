//! Upload from a stopped local Worker through the authenticated JSONL importer.
use super::{Client, Environment, HANDSHAKE, Link, Settings, Stream, encode, exchange, invalid};
use crate::worker::relay::snapshot::{self, TransferProgress, channel};
use crate::{
    platform::{WorkerLease, config},
    transfer_ledger::TransferLedger,
    worker::{dispatcher, environment::LocalEnvironment, storage::Storage},
};
use memnive_core::{Cancel, Core, ScopeId};
use memnive_protocol::relay::{
    ImportOutcome, Row, Transfer, TransferFrame, TransferReply, UploadDestination,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scope {
    pub scope_id: Uuid,
    pub name: String,
    pub log_of: Option<Uuid>,
    #[serde(default)]
    pub allow_capture: bool,
    pub allow_generation: bool,
    pub allow_embedding: bool,
    #[serde(skip)]
    pub pending: usize,
    #[serde(skip)]
    pub pending_digest: String,
    #[serde(skip)]
    pub mapped: Option<Uuid>,
}

pub type Destinations = BTreeMap<Uuid, UploadDestination>;

fn destination_changed() -> io::Error {
    channel::upstream_error(
        io::ErrorKind::InvalidInput,
        io::Error::other("CONFLICT: Upload destination changed. Review the upload again."),
    )
}

impl Scope {
    pub fn destination(&self, id: Uuid) -> UploadDestination {
        UploadDestination {
            scope_id: id.to_string(),
            allow_generation: self.allow_generation,
            allow_embedding: self.allow_embedding,
        }
    }
}

#[derive(Default)]
pub struct Report {
    pub saved: usize,
    pub duplicates: usize,
    pub rejected: usize,
    pub reasons: BTreeMap<String, usize>,
    pub may_have_sent: bool,
}

impl Report {
    fn row_bytes(&mut self, row: &Row, overhead: usize) -> io::Result<Option<usize>> {
        let len = serde_json::to_vec(row)?.len();
        if len + overhead > memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES {
            self.reject("PAYLOAD_TOO_LARGE: Memory exceeds the relay frame limit".into());
            return Ok(None);
        }
        Ok(Some(len))
    }

    fn reject(&mut self, reason: String) {
        self.rejected += 1;
        *self.reasons.entry(reason).or_default() += 1;
    }
}

pub struct Upload<'a> {
    lease: &'a WorkerLease,
    core: Option<Arc<Core>>,
    cancel: Cancel,
    progress: Option<snapshot::Progress>,
    admin: Link,
    pub(in crate::worker::relay) stream: Box<dyn Stream>,
    database: Uuid,
}

fn request(method: &str, params: Value) -> Value {
    let id = Uuid::now_v7();
    let mut request = json!({"jsonrpc":"2.0","id":id,"requestId":id,"method":method});
    request["params"] = params;
    request
}

impl<'a> Upload<'a> {
    pub async fn connect(lease: &'a WorkerLease, settings: &Settings) -> io::Result<Self> {
        Self::open(lease, settings, None).await
    }

    pub async fn preview(
        lease: &'a WorkerLease,
        settings: &Settings,
        cancel: Cancel,
    ) -> io::Result<Self> {
        Self::open(lease, settings, Some(cancel)).await
    }

    async fn open(
        lease: &'a WorkerLease,
        settings: &Settings,
        cancel: Option<Cancel>,
    ) -> io::Result<Self> {
        let paths = &lease.paths;
        if settings.registration().is_none() || settings.is_client() {
            return Err(invalid());
        }
        let environment = Environment::from(&LocalEnvironment::detect(paths)?);
        let client = Client::new(settings.clone(), environment, paths.home.clone());
        Self::start(lease, Arc::new(client), cancel).await
    }

    pub(in crate::worker::relay) async fn start(
        lease: &'a WorkerLease,
        client: Arc<Client>,
        cancel: Option<Cancel>,
    ) -> io::Result<Self> {
        let mut admin = Link::admin(client).await.map_err(channel::transport)?;
        let (stream, database) = timeout(HANDSHAKE, admin.open_transfer())
            .await
            .map_err(io::Error::from)
            .and_then(|result| result)
            .map_err(channel::transport)?;
        let core = if cancel.is_some() {
            // Storage::open also creates a database and releases abandoned work.
            let path = &lease.paths.database;
            if path.with_file_name("restore-pending.json").try_exists()? {
                return Err(io::Error::other("Local restore pending."));
            }
            if path.try_exists()? {
                if path.metadata()?.len() == 0 {
                    return Err(invalid());
                }
                Some(Arc::new(Core::open(path).map_err(io::Error::other)?))
            } else {
                None
            }
        } else {
            let Storage::Available { core, .. } = Storage::open(&lease.paths) else {
                return Err(io::Error::other("Cannot open the local database."));
            };
            Some(core)
        };
        Ok(Self {
            lease,
            core,
            cancel: cancel.unwrap_or_default(),
            progress: None,
            admin,
            stream,
            database,
        })
    }

    pub fn set_progress(&mut self, report: impl Fn(TransferProgress) + Send + Sync + 'static) {
        self.progress = Some(Box::new(report));
    }

    pub fn database(&self) -> Uuid {
        self.database
    }

    pub fn local(&self, ledger: Option<&TransferLedger>) -> io::Result<Vec<Scope>> {
        if let Some(ledger) = ledger {
            ledger.check_database(self.database)?;
        }
        let mut config = config::read_optional(&self.lease.paths.root.join("config.json"))
            .map_err(|_| io::Error::other("Cannot read local Scope permissions."))?
            .unwrap_or_default();
        let cancel = &self.cancel;
        let mut local = Vec::new();
        let Some(core) = &self.core else {
            return Ok(local);
        };
        let scopes = core.list_scopes(cancel).map_err(io::Error::other)?;
        config.retain_work_permissions(&scopes);
        for scope in scopes
            .into_iter()
            .filter(|s| crate::scope_host::is_work_scope(&s.name))
        {
            let permission = config.scope_permission(scope.id);
            let scope_id = Uuid::from_bytes(*scope.id.as_bytes());
            let mut pending = 0;
            // Core exports in stable save order, independent of page boundaries.
            let mut digest = Sha256::new();
            let mut after = None;
            loop {
                let page = core
                    .export_memories(scope.id, 16, after, cancel)
                    .map_err(io::Error::other)?;
                for row in page.memories {
                    let id = Uuid::from_bytes(*row.attributes.input_id.as_bytes());
                    if !ledger
                        .map(|l| l.contains(id))
                        .transpose()
                        .map_err(io::Error::other)?
                        .unwrap_or(false)
                    {
                        digest.update(id.as_bytes());
                        pending += 1;
                    }
                }
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            local.push(Scope {
                scope_id,
                name: scope.name,
                pending,
                pending_digest: crate::encoding::hex(&digest.finalize()),
                log_of: permission.log_of.map(|id| Uuid::from_bytes(*id.as_bytes())),
                allow_capture: permission.captures(),
                allow_generation: permission.allow_generation,
                allow_embedding: permission.allow_embedding,
                mapped: ledger
                    .map(|l| l.scope(scope_id))
                    .transpose()
                    .map_err(io::Error::other)?
                    .flatten(),
            });
        }
        Ok(local)
    }

    async fn admin(&mut self, method: &str, params: Value) -> io::Result<Value> {
        let mut reply = self
            .admin
            .forward(&request(method, params), method)
            .await
            .ok_or_else(invalid)?;
        if reply.closed || reply.value["result"]["ok"] != true {
            let error = io::Error::other(format!(
                "Upstream {method} failed: {}",
                reply.value["error"]["data"]["code"]
            ));
            return Err(if self.admin.stream.is_none() {
                channel::transport(error)
            } else {
                error
            });
        }
        Ok(reply.value["result"]["value"].take())
    }

    pub async fn upstream(&mut self) -> io::Result<Vec<Scope>> {
        let mut scopes = Vec::new();
        let mut params = json!({});
        loop {
            self.cancel.check().map_err(io::Error::other)?;
            let mut result = self.admin("admin.scope.list", params).await?;
            scopes.extend(serde_json::from_value::<Vec<Scope>>(
                result["items"].take(),
            )?);
            let Some(cursor) = result["nextCursor"].as_str() else {
                break;
            };
            params = json!({"cursor":cursor});
        }
        Ok(scopes)
    }

    pub async fn create(
        &mut self,
        local: &Scope,
        name: &str,
        main: Option<Uuid>,
    ) -> io::Result<Uuid> {
        self.cancel.check().map_err(io::Error::other)?;
        let mut params = json!({"allowGeneration":local.allow_generation,"allowEmbedding":local.allow_embedding});
        if let Some(main) = main {
            params["logOf"] = json!(main);
            params["allowCapture"] = json!(local.allow_capture);
        } else {
            params["name"] = json!(name);
        }
        let value = self.admin("admin.scope.create", params).await?;
        let id: Uuid = serde_json::from_value(value["scopeId"].clone())?;
        if main.is_some() {
            // Hook admission matches log Scopes by name across destinations.
            self.admin("admin.scope.update", json!({"scopeId":id,"name":name}))
                .await?;
        }
        Ok(id)
    }

    fn frame(&self, local: Uuid, target: &str, action: Transfer) -> io::Result<TransferFrame> {
        let request = request(
            "admin.data.import",
            json!({"source":"terminal","scopeMappings":{(local.to_string()):target}}),
        );
        Ok(TransferFrame {
            request,
            generation: self.admin.generation.clone().ok_or_else(invalid)?,
            action,
        })
    }

    async fn transfer(
        &mut self,
        local: Uuid,
        target: &str,
        action: Transfer,
        before_send: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<TransferReply> {
        let frame = self.frame(local, target, action)?;
        let bytes = encode(&frame)?;
        crate::capture::Store::refuse_pending_forgets(&self.lease.paths)?;
        self.cancel.check().map_err(io::Error::other)?;
        before_send()?;
        let cancel = self.cancel.clone();
        let exchange = exchange(&mut self.stream, &frame.request, &bytes);
        let mut reply = tokio::select! {
            result = exchange => result,
            () = async {
                while !cancel.is_cancelled() {
                    sleep(std::time::Duration::from_millis(100)).await;
                }
                // Give the in-flight batch a chance to acknowledge before disconnecting.
                let grace = crate::process_environment::internal_test_timeout(
                    "MEMNIVE_INTERNAL_UPLOAD_CANCEL_GRACE_MS",
                )
                .unwrap_or(std::time::Duration::from_secs(5));
                sleep(grace).await;
            } => Err(io::Error::other("Transfer cancelled.")),
        }
        .map_err(channel::transport)?;
        if reply.closed
            || reply.value["id"] != frame.request["id"]
            || reply.value["jsonrpc"] != "2.0"
        {
            return Err(invalid());
        }
        if let Some(error) = reply.value.get("error") {
            if error["data"]["code"] == "CONFLICT"
                && error["data"]["requestId"] == frame.request["requestId"]
                && memnive_protocol::contract::error_response().is_valid(&reply.value)
            {
                return Err(destination_changed());
            }
            return Err(io::Error::other(format!(
                "Upstream import failed: {}",
                error["data"]["code"]
            )));
        }
        Ok(serde_json::from_value(reply.value["result"].take())?)
    }

    async fn send_batch(
        &mut self,
        ledger: &mut TransferLedger,
        local: Uuid,
        destination: &UploadDestination,
        rows: Vec<Row>,
        report: &mut Report,
    ) -> io::Result<()> {
        let ids = rows
            .iter()
            .map(|r| r.key.parse::<Uuid>().map_err(|_| invalid()))
            .collect::<io::Result<Vec<_>>>()?;
        let action = Transfer::Import {
            rows,
            destination: Some(destination.clone()),
        };
        let response = self
            .transfer(local, &destination.scope_id, action, || {
                ledger.begin_batch(&ids).map_err(io::Error::other)?;
                report.may_have_sent = true;
                Ok(())
            })
            .await;
        // A confirmed pre-save conflict leaves this batch eligible for review
        // and retry. Keep uncertain writes in flight on a lost reply.
        if let Err(error) = &response
            && snapshot::Download::upstream_kind(error) == Some(io::ErrorKind::InvalidInput)
        {
            ledger.finish_batch(&ids, []).map_err(io::Error::other)?;
            report.may_have_sent = report.saved + report.duplicates > 0;
        }
        let TransferReply::Imported { outcomes } = response? else {
            return Err(invalid());
        };
        if outcomes.len() != ids.len() {
            return Err(invalid());
        }
        let mut confirmed = Vec::new();
        for (id, outcome) in ids.iter().copied().zip(outcomes) {
            match outcome {
                ImportOutcome::Saved => {
                    report.saved += 1;
                    confirmed.push(id);
                }
                ImportOutcome::Duplicate => {
                    report.duplicates += 1;
                    confirmed.push(id);
                }
                ImportOutcome::Conflict => {
                    report.reject("Conflicting content for the same original ID".into());
                }
                ImportOutcome::Invalid(reason) => report.reject(reason),
            }
        }
        report.may_have_sent = report.saved + report.duplicates > 0;
        ledger
            .finish_batch(&ids, confirmed)
            .map_err(io::Error::other)
    }

    pub async fn send(
        &mut self,
        ledger: &mut TransferLedger,
        scopes: &[Scope],
        destinations: &Destinations,
        report: &mut Report,
    ) -> io::Result<()> {
        ledger.check_database(self.database)?;
        let cancel = self.cancel.clone();
        let Some(core) = self.core.clone() else {
            return Ok(());
        };
        // Recheck actual IDs, even if a stale plan supplies a different name.
        let work: BTreeSet<_> = core
            .list_scopes(&cancel)
            .map_err(io::Error::other)?
            .into_iter()
            .filter(|s| crate::scope_host::is_work_scope(&s.name))
            .map(|s| Uuid::from_bytes(*s.id.as_bytes()))
            .collect();
        let scopes = scopes
            .iter()
            .filter(|s| work.contains(&s.scope_id) && s.pending > 0);
        let total = scopes.clone().map(|scope| scope.pending as u64).sum();
        let mut previous = 0;
        let mut last = std::time::Instant::now();
        let mut notify = |progress: &Option<snapshot::Progress>, report: &Report| {
            let done = (report.saved + report.duplicates + report.rejected) as u64;
            if let Some(progress) = progress
                && (done == 0 || snapshot::advanced(previous, done, total, Some(last)))
            {
                progress(TransferProgress::Transferring { done, total });
                last = std::time::Instant::now();
                previous = done;
            }
        };
        notify(&self.progress, report);
        let redact = dispatcher::redactor(&self.lease.paths.home)
            .map_err(|e| io::Error::other(e.message.into_owned()))?;
        let mut environments = BTreeMap::new();
        for env in core.list_environments(&cancel).map_err(io::Error::other)? {
            let latest = env.history.last().ok_or_else(invalid)?;
            environments.insert(
                env.id,
                Environment {
                    id: env.id.to_string(),
                    name: latest.info.name.clone(),
                    os: latest.info.os.clone(),
                    os_version: latest.info.os_version.clone(),
                },
            );
        }
        let mut registered = BTreeSet::new();
        for scope in scopes {
            let local = scope.scope_id;
            let target = ledger
                .scope(local)
                .map_err(io::Error::other)?
                .ok_or_else(destination_changed)?
                .to_string();
            let destination = destinations
                .get(&local)
                .filter(|d| d.scope_id == target)
                .ok_or_else(destination_changed)?;
            let mut after = None;
            // Request IDs have fixed width. Count the entire envelope for singleton batches.
            let empty = self.frame(
                local,
                &target,
                Transfer::Import {
                    rows: Vec::new(),
                    destination: Some(destination.clone()),
                },
            )?;
            let overhead = serde_json::to_vec(&empty)?.len();
            let mut rows = Vec::new();
            let mut bytes = 0;
            loop {
                let page = core
                    .export_memories(ScopeId::from_bytes(*local.as_bytes()), 16, after, &cancel)
                    .map_err(io::Error::other)?;
                for memory in page.memories {
                    cancel.check().map_err(io::Error::other)?;
                    let a = memory.attributes;
                    let original = Uuid::from_bytes(*a.input_id.as_bytes());
                    if ledger.contains(original).map_err(io::Error::other)? {
                        continue;
                    }
                    if a.speaker
                        .as_deref()
                        .is_some_and(crate::redaction::contains_secret)
                    {
                        report.reject("INVALID_ARGUMENT: Invalid speaker".into());
                        notify(&self.progress, report);
                        continue;
                    }
                    let occurred_at = a.occurred_at.unwrap_or(a.saved_at);
                    if !crate::api::UTC_MILLIS.contains(&occurred_at) {
                        report.reject("INVALID_ARGUMENT: Invalid timestamp".into());
                        notify(&self.progress, report);
                        continue;
                    }
                    let row = Row {
                        scope: target.clone(),
                        key: original.to_string(),
                        environment: a.environment_id.to_string(),
                        body: redact(&memory.body),
                        source_tag: a.source_tag.as_deref().map(&redact),
                        speaker: a.speaker,
                        conversation: a.conversation_id.map(|id| id.to_string()),
                        time_zone: Some(a.saved_time_zone),
                        occurred_at: Some(occurred_at),
                    };
                    let Some(len) = report.row_bytes(&row, overhead)? else {
                        notify(&self.progress, report);
                        continue;
                    };
                    if !rows.is_empty() && (rows.len() >= 128 || bytes + len > 4 * 1024 * 1024) {
                        self.send_batch(
                            ledger,
                            local,
                            destination,
                            std::mem::take(&mut rows),
                            report,
                        )
                        .await?;
                        notify(&self.progress, report);
                        bytes = 0;
                    }
                    if registered.insert(a.environment_id) {
                        let env = environments.get(&a.environment_id).ok_or_else(invalid)?;
                        if !matches!(
                            self.transfer(
                                local,
                                &target,
                                Transfer::Register {
                                    environments: vec![env.clone()]
                                },
                                || Ok(())
                            )
                            .await?,
                            TransferReply::Registered
                        ) {
                            return Err(invalid());
                        }
                    }
                    rows.push(row);
                    bytes += len + 1;
                }
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            if !rows.is_empty() {
                self.send_batch(ledger, local, destination, rows, report)
                    .await?;
                notify(&self.progress, report);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_row_limit_counts_escaping_and_frame_overhead() {
        let mut row = Row {
            scope: Uuid::new_v4().to_string(),
            environment: Uuid::new_v4().to_string(),
            key: Uuid::new_v4().to_string(),
            body: String::new(),
            time_zone: None,
            speaker: None,
            source_tag: None,
            conversation: None,
            occurred_at: None,
        };
        let mut report = Report::default();
        let overhead = 320;
        let room = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES
            - overhead
            - serde_json::to_vec(&row).unwrap().len();
        row.body = "\n".repeat(room / 2);
        row.body.push_str(&"x".repeat(room % 2));
        assert!(report.row_bytes(&row, overhead).unwrap().is_some());
        row.body.push('x');
        assert!(report.row_bytes(&row, overhead).unwrap().is_none());
        assert_eq!(report.rejected, 1);
        assert!(
            report
                .reasons
                .keys()
                .next()
                .unwrap()
                .contains("PAYLOAD_TOO_LARGE")
        );
    }
}
