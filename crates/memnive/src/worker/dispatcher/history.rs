use super::transfer;
use super::{
    CoreDispatcher, DispatchError, DispatchResult, Storage, conflict,
    imports::{Counts, conversation},
    not_found, records,
};
use crate::platform::PlatformPaths;
use crate::{
    directory_settings::{self, EffectiveSettings},
    history::{
        chunks::{Chunk, Keys},
        default_root, reader, reason,
    },
    keys::{FINGERPRINT_KEY, REDACTION_KEY},
    platform::{
        capture_since::{CaptureAgent, CaptureSnapshot},
        directories::directory_key,
    },
};
use chrono::{DateTime, FixedOffset};
use memnive_core::EnvironmentId;
use memnive_core::{Cancel, Core, MAX_DEDUPE_KEYS, SaveInput, SaveManyOutcome, Scope, ScopeId};
use memnive_protocol::relay::{Project, Transfer, TransferReply};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::Duration,
};
mod scan;

fn group_key(keys: &Keys, agent: CaptureAgent, directory: &str) -> String {
    keys.digest(&json!([
        "memnive-history-group",
        2,
        agent.source(),
        directory
    ]))
}

fn dedupe_key(session: &str, event: &str, index: usize) -> Vec<u8> {
    format!("memnive-history:{session}:{event}:{index}").into_bytes()
}

struct AgyEvent {
    chunks: Vec<SaveInput>,
    next_key: Vec<u8>,
}

impl AgyEvent {
    fn save(self, core: &Core, cancel: &Cancel, counts: &mut Counts) -> DispatchResult<()> {
        let keys: Vec<&[u8]> = self
            .chunks
            .iter()
            .map(|chunk| chunk.dedupe_key.as_deref().expect("history key"))
            .chain([self.next_key.as_slice()])
            .collect();
        let mut hits = Vec::with_capacity(keys.len());
        for batch in keys.chunks(MAX_DEDUPE_KEYS) {
            hits.extend(core.dedupe_scopes(batch, cancel)?);
        }
        let (next, chunks) = hits.split_last().expect("next key");
        let scope = self.chunks[0].scope_id;
        let present = chunks
            .iter()
            .filter(|scopes| scopes.contains(&scope))
            .count();
        if !next.contains(&scope) && (present == 0 || present == chunks.len()) {
            let outcomes = core.save_many(&self.chunks, cancel)?;
            if !outcomes
                .iter()
                .any(|o| matches!(o, SaveManyOutcome::Conflict))
            {
                counts.add(outcomes);
                return Ok(());
            }
        }
        counts.add_conflicts(self.chunks.len());
        Ok(())
    }
}

#[derive(Default)]
struct ImportBatch {
    saves: Vec<SaveInput>,
    agy_events: Vec<AgyEvent>,
}

impl ImportBatch {
    fn save(
        self,
        core: &Core,
        cancel: &Cancel,
        counts: &mut BTreeMap<ScopeId, Counts>,
    ) -> DispatchResult<()> {
        if !self.saves.is_empty() {
            let outcomes = core.save_many(&self.saves, cancel)?;
            for (save, outcome) in self.saves.iter().zip(outcomes) {
                counts.entry(save.scope_id).or_default().add_one(&outcome);
            }
        }
        for event in self.agy_events {
            let scope = event.chunks[0].scope_id;
            event.save(core, cancel, counts.entry(scope).or_default())?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Batch {
    sessions: BTreeMap<String, SessionRange>,
}

struct SessionRange {
    count: usize,
    first: DateTime<FixedOffset>,
    last: DateTime<FixedOffset>,
}

struct DirectoryGroup {
    directory: String,
    sessions: SessionRange,
    suggestion: Value,
}

struct PreparedSource {
    status: Value,
    groups: Vec<DirectoryGroup>,
}

pub(in crate::worker) type ReadSettings =
    Box<dyn Fn(&Path, Duration) -> io::Result<EffectiveSettings> + Send>;

pub(in crate::worker) struct ReadPlan {
    environment_id: memnive_core::EnvironmentId,
    home: PathBuf,
    keys: Keys,
    directory: Option<PathBuf>,
    mappings: HashMap<String, ScopeId>,
    scopes: Vec<Scope>,
    aliases: OnceLock<BTreeMap<PathBuf, Option<ScopeId>>>,
    apply: bool,
    sources: Vec<(CaptureAgent, PathBuf)>,
    external_config_roots: Vec<PathBuf>,
    pub(in crate::worker) read_settings: ReadSettings,
    permissions: Vec<Value>,
    snapshot: Arc<Snapshot>,
}

struct Snapshot {
    local_generation: Option<[u8; 16]>,
    deletions: u64,
    revision: i64,
    cancel: Cancel,
    targets: BTreeSet<ScopeId>,
}

type ScopeCounts = BTreeMap<ScopeId, Counts>;

pub(in crate::worker) struct DbRequest {
    snapshot: Arc<Snapshot>,
    batch: ImportBatch,
    counts: Arc<Mutex<ScopeCounts>>,
    reply: mpsc::Sender<DispatchResult<()>>,
}

impl Snapshot {
    fn core<'a>(&self, dispatcher: &'a CoreDispatcher<'_>) -> DispatchResult<&'a Core> {
        self.cancel.check()?;
        if self.deletions != dispatcher.work.deletions() {
            return Err(conflict("Data was deleted during history import"));
        }
        let core = dispatcher.core()?;
        if !matches!(&dispatcher.storage, Storage::Available { generation, .. } if Some(*generation) == self.local_generation)
        {
            return Err(conflict("Database generation changed"));
        }
        Ok(core)
    }
}

fn validate_target(
    scope: ScopeId,
    scopes: &[Scope],
    config: &crate::platform::config::Config,
) -> DispatchResult<()> {
    if !scopes
        .iter()
        .any(|item| item.id == scope && crate::scope_host::is_work_scope(&item.name))
    {
        return Err(not_found());
    }
    if !config.scope_permission(scope).is_log() {
        return Err(super::reason(
            super::invalid("History import requires a log Scope"),
            "SCOPE_ROLE_MISMATCH",
        ));
    }
    Ok(())
}

impl DbRequest {
    pub(in crate::worker) fn cancel(&self) -> &Cancel {
        &self.snapshot.cancel
    }

    pub(in crate::worker) fn execute(self, dispatcher: &CoreDispatcher<'_>) {
        // Automatic forget runs off the dispatcher thread. Keep it out between
        // checking the deletion counter and committing this file.
        let _delivery = dispatcher.work.lock_capture_delivery();
        let mut counts = self.counts.lock().expect("history file counts");
        let cancel = &self.snapshot.cancel;
        let result = self.snapshot.core(dispatcher).and_then(|core| {
            let config = dispatcher.config()?;
            if config.revision != self.snapshot.revision {
                return Err(conflict("Configuration revision changed"));
            }
            if !self.snapshot.targets.is_empty() {
                let scopes = core.list_scopes(cancel)?;
                for scope in &self.snapshot.targets {
                    validate_target(*scope, &scopes, &config)?;
                }
            }
            let saved = self.batch.save(core, cancel, &mut counts);
            // An agy event can fail after an earlier event was saved.
            dispatcher.work.wake_lanes();
            saved
        });
        let _ = self.reply.send(result);
    }
}

impl ReadPlan {
    fn save(
        &self,
        post: &mut impl FnMut(DbRequest) -> DispatchResult<()>,
        batch: ImportBatch,
        counts: &mut ScopeCounts,
    ) -> DispatchResult<()> {
        self.snapshot.cancel.check()?;
        let file = Arc::new(Mutex::new(ScopeCounts::new()));
        let (reply, receive) = mpsc::channel();
        post(DbRequest {
            snapshot: Arc::clone(&self.snapshot),
            batch,
            counts: Arc::clone(&file),
            reply,
        })?;
        let result = loop {
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) if !self.snapshot.cancel.is_cancelled() => {
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    break Err(memnive_core::Error::Cancelled.into());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(DispatchError::internal()),
            }
        };
        // Cancellation may abandon a queued request, but must wait for an
        // in-flight file so earlier committed events are included in the reply.
        for (&scope, count) in file.lock().expect("history file counts").iter() {
            counts.entry(scope).or_default().merge(&count.0);
        }
        result
    }

    fn prepare(
        &self,
        agent: CaptureAgent,
        root: PathBuf,
        directory_filter: Option<&Path>,
        save: impl FnMut(ImportBatch) -> DispatchResult<()>,
    ) -> DispatchResult<PreparedSource> {
        self.snapshot.cancel.check()?;
        let mut status = json!({"source":agent.source(),"found":false,"issues":{}});
        let capture = CaptureSnapshot::read(&self.home, &[agent]).and_then(|capture| {
            // Session directories are canonical match keys. Normalize the
            // boundaries the same way on the reader thread, once per scan.
            let boundaries = (agent == CaptureAgent::Codex)
                .then(|| {
                    scan::ProjectBoundaries::resolve(
                        &self.home,
                        &self.external_config_roots,
                        &capture,
                    )
                })
                .transpose()?;
            Ok((capture, boundaries))
        });
        let Ok((capture, boundaries)) = capture else {
            status["issues"]["SETTINGS_UNAVAILABLE"] = json!(1);
            return Ok(PreparedSource {
                status,
                groups: Vec::new(),
            });
        };
        let input = reader::Input {
            agent,
            root,
            now: chrono::Utc::now().timestamp_millis(),
            keys: self.keys.clone(),
            capture,
        };
        let (batch, found, mut issues) = read_source(
            &input,
            directory_filter,
            self.apply.then_some(&self.mappings),
            self.environment_id,
            &self.snapshot.cancel,
            save,
        )?;
        let mut groups = Vec::with_capacity(batch.sessions.len());
        for (directory, sessions) in batch.sessions {
            self.snapshot.cancel.check()?;
            let path = Path::new(&directory);
            let settings = match agent {
                CaptureAgent::Codex => scan::settings(
                    path,
                    boundaries.as_ref().expect("Codex boundaries"),
                    &input.capture,
                    &self.read_settings,
                ),
                CaptureAgent::ClaudeCode | CaptureAgent::Agy => {
                    match input.capture.shared_settings.lookup_key(path) {
                        None => Ok(EffectiveSettings::Missing),
                        Some(entry) if !entry.enabled => Ok(EffectiveSettings::Disabled),
                        Some(entry) if entry.access.validate().is_err() => Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Invalid directory grant",
                        )),
                        Some(entry) => Ok(EffectiveSettings::Enabled(
                            directory_settings::DirectorySettings {
                                connection: None,
                                access: entry.access.clone(),
                            },
                        )),
                    }
                }
            };
            let suggestion = if let Ok(settings) = settings {
                let aliases = self
                    .aliases
                    .get_or_init(|| scan::project_paths(&self.scopes, self.environment_id));
                scan::suggestion(path, &self.scopes, aliases, settings)
            } else {
                *issues.entry("SETTINGS_UNAVAILABLE".into()).or_default() += 1;
                json!({"scopeId":null,"reason":"none"})
            };
            groups.push(DirectoryGroup {
                directory,
                sessions,
                suggestion,
            });
        }
        status["found"] = json!(found);
        status["issues"] = json!(issues);
        Ok(PreparedSource { status, groups })
    }
}

fn sources(input: &Value, home: &Path) -> DispatchResult<Vec<(CaptureAgent, PathBuf)>> {
    let selected = input["sources"].as_array();
    [
        CaptureAgent::Codex,
        CaptureAgent::ClaudeCode,
        CaptureAgent::Agy,
    ]
    .into_iter()
    .filter(|agent| selected.is_none_or(|list| list.iter().any(|name| name == agent.source())))
    .map(|agent| {
        let root = match input["roots"][agent.source()].as_str() {
            Some(root) => home.join(root),
            None => default_root(agent.source(), home, |name| std::env::var_os(name))?,
        };
        Ok((agent, root))
    })
    .collect()
}
fn settings_reader(home: &Path, mut environment: BTreeMap<String, String>) -> ReadSettings {
    // A real project still needs Codex's merged settings. Use the selected
    // profile for its user layer, respecting an explicit CODEX_HOME.
    if let Some(home) = home.to_str() {
        crate::platform::set_variable(&mut environment, "HOME", home.to_owned());
        #[cfg(windows)]
        crate::platform::set_variable(&mut environment, "USERPROFILE", home.to_owned());
    }
    Box::new(move |directory, timeout| {
        let runtime = tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
        runtime.block_on(async {
            tokio::time::timeout(
                timeout,
                directory_settings::read_effective(directory, &environment, timeout),
            )
            .await?
        })
    })
}

impl CoreDispatcher<'_> {
    pub(super) fn history_transfer(
        &self,
        method: &str,
        input: &Value,
        peer: EnvironmentId,
        action: Transfer,
    ) -> DispatchResult<TransferReply> {
        let config = self.config()?;
        let scopes = self.work_scopes()?;
        let mut targets = BTreeSet::new();
        if method == "admin.history.import" {
            if super::integer::<i64>(&input["expectedConfigRevision"])? != Some(config.revision) {
                return Err(conflict("Configuration revision changed"));
            }
            for value in input["mappings"]
                .as_object()
                .expect("validated mappings")
                .values()
                .filter(|v| v.is_string())
            {
                let id = super::connection::id(value);
                validate_target(id, &scopes, &config)?;
                targets.insert(id);
            }
        }
        match action {
            Transfer::Inspect => {
                let projects: Vec<_> = scopes
                    .iter()
                    .filter_map(|s| {
                        let permission = config.scope_permission(s.id);
                        permission.is_log().then(|| Project {
                            generation: permission.allow_generation,
                            embedding: permission.allow_embedding,
                            ..transfer::project(s, peer)
                        })
                    })
                    .collect();
                Ok(TransferReply::Projects {
                    revision: config.revision,
                    projects,
                })
            }
            Transfer::History { rows, next } if method == "admin.history.import" => {
                let mut batch = ImportBatch::default();
                let chunks = rows
                    .into_iter()
                    .map(|row| {
                        let id = row.scope.parse().map_err(|_| super::denied())?;
                        if !targets.contains(&id)
                            || row.environment != peer.to_string()
                            || !row.key.starts_with("memnive-history:")
                        {
                            return Err(super::denied());
                        }
                        let key = row.key.as_bytes().to_vec();
                        transfer::save(row, id, key)
                    })
                    .collect::<DispatchResult<Vec<_>>>()?;
                if let Some(next) = next {
                    if !next.starts_with("memnive-history:")
                        || chunks.is_empty()
                        || chunks.iter().any(|c| c.scope_id != chunks[0].scope_id)
                    {
                        return Err(super::denied());
                    }
                    batch.agy_events.push(AgyEvent {
                        chunks,
                        next_key: next.into_bytes(),
                    });
                } else {
                    batch.saves = chunks;
                }
                let mut counts = ScopeCounts::default();
                batch.save(self.core()?, &self.cancel, &mut counts)?;
                self.work.wake_lanes();
                Ok(TransferReply::Stored {
                    counts: counts
                        .into_iter()
                        .map(|(id, count)| (id.to_string(), count.0))
                        .collect(),
                })
            }
            _ => Err(super::denied()),
        }
    }
}

pub(super) fn remote(
    paths: &PlatformPaths,
    peer: EnvironmentId,
    method: &str,
    input: &Value,
    cancel: &Cancel,
    info: TransferReply,
    call: &transfer::Call<'_>,
) -> DispatchResult {
    let TransferReply::Projects { revision, projects } = info else {
        return Err(DispatchError::internal());
    };
    let permissions = projects
        .iter()
        .map(|p| json!({"scopeId":p.id,"generation":p.generation,"embedding":p.embedding}))
        .collect();
    let scopes = projects
        .into_iter()
        .map(|p| transfer::scope(p, peer))
        .collect::<DispatchResult<_>>()?;
    let mappings = input["mappings"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| v.is_string())
        .map(|(k, v)| (k.clone(), super::connection::id(v)))
        .collect();
    let keys = Keys {
        fingerprint: super::write::key(&paths.home, FINGERPRINT_KEY)?,
        redaction: super::write::key(&paths.home, REDACTION_KEY)?,
    };
    let environment = crate::process_environment::read()?;
    let plan = ReadPlan {
        environment_id: peer,
        home: paths.home.clone(),
        keys,
        directory: input["directory"].as_str().map(PathBuf::from),
        mappings,
        scopes,
        aliases: OnceLock::new(),
        apply: method == "admin.history.import",
        sources: sources(input, &paths.home)?,
        external_config_roots: scan::external_config_roots(&paths.home, &environment),
        read_settings: settings_reader(&paths.home, environment),
        permissions,
        snapshot: Arc::new(Snapshot {
            targets: BTreeSet::new(),
            local_generation: None,
            deletions: 0,
            revision,
            cancel: cancel.clone(),
        }),
    };
    plan.run_with(|batch, counts| {
        let zone = crate::worker::relay::time_zone()
            .map_err(|message| DispatchError::new("FAILED_PRECONDITION", -32002, message))?;
        let encode = |save: &SaveInput| {
            let key = std::str::from_utf8(save.dedupe_key.as_deref().expect("history key"))
                .expect("ASCII history key");
            let mut row = transfer::row(save, key.into());
            row.time_zone = Some(zone.clone());
            row
        };
        let mut send = |rows, next| {
            let TransferReply::Stored { counts: received } =
                call(Transfer::History { rows, next })?
            else {
                return Err(DispatchError::internal());
            };
            for (id, values) in received {
                counts
                    .entry(id.parse().map_err(|_| DispatchError::internal())?)
                    .or_default()
                    .merge(&values);
            }
            Ok::<_, DispatchError>(())
        };
        if batch.saves.is_empty() && batch.agy_events.is_empty() {
            send(Vec::new(), None)?;
        }
        transfer::send_rows(batch.saves.iter().map(encode), |rows| send(rows, None))?;
        for event in batch.agy_events {
            send(
                event.chunks.iter().map(encode).collect(),
                Some(String::from_utf8(event.next_key).expect("ASCII history key")),
            )?;
        }
        Ok(())
    })
}
impl CoreDispatcher<'_> {
    pub(in crate::worker) fn prepare_history(
        &self,
        method: &str,
        input: &Value,
    ) -> DispatchResult<ReadPlan> {
        let deletions = self.work.deletions();
        let environment = self.process_environment()?;
        let apply = method == "admin.history.import";
        let directory = input["directory"].as_str().map(PathBuf::from);
        if directory.as_deref().is_some_and(Path::is_relative) {
            return Err(super::invalid("History directory must be an absolute path"));
        }
        let config = self.config()?;
        if apply
            && super::integer::<i64>(&input["expectedConfigRevision"])? != Some(config.revision)
        {
            return Err(conflict("Configuration revision changed"));
        }
        let mut scopes = self.work_scopes()?;
        let mut mappings = HashMap::new();
        if apply {
            for (key, value) in input["mappings"].as_object().expect("validated mappings") {
                if let Some(value) = value.as_str() {
                    let scope: ScopeId = value.parse().expect("validated Scope ID");
                    validate_target(scope, &scopes, &config)?;
                    mappings.insert(key.clone(), scope);
                }
            }
        }
        let keys = Keys {
            fingerprint: self.key(FINGERPRINT_KEY)?,
            redaction: self.key(REDACTION_KEY)?,
        };
        scopes.retain(|scope| config.scope_permission(scope.id).is_log());
        let permissions = scopes.iter().map(|scope| {
            let permission = config.scope_permission(scope.id);
            json!({"scopeId":scope.id.to_string(),"generation":permission.allow_generation,"embedding":permission.allow_embedding})
        }).collect();
        let sources = sources(input, &self.paths.home)?;
        let Storage::Available { generation, .. } = &self.storage else {
            return Err(DispatchError::internal());
        };
        let targets = mappings.values().copied().collect();
        Ok(ReadPlan {
            environment_id: self.environment_id()?,
            home: self.paths.home.clone(),
            keys,
            directory,
            mappings,
            scopes,
            aliases: OnceLock::new(),
            apply,
            sources,
            external_config_roots: scan::external_config_roots(&self.paths.home, &environment),
            read_settings: settings_reader(&self.paths.home, environment),
            permissions,
            snapshot: Arc::new(Snapshot {
                targets,
                local_generation: Some(*generation),
                deletions,
                revision: config.revision,
                cancel: self.cancel.clone(),
            }),
        })
    }
}

impl ReadPlan {
    pub(in crate::worker) fn method(&self) -> &'static str {
        if self.apply {
            "admin.history.import"
        } else {
            "admin.history.scan"
        }
    }

    pub(in crate::worker) fn run(
        self,
        mut post: impl FnMut(DbRequest) -> DispatchResult<()>,
    ) -> DispatchResult {
        self.run_with(|batch, counts| self.save(&mut post, batch, counts))
    }

    fn run_with(
        &self,
        mut save: impl FnMut(ImportBatch, &mut ScopeCounts) -> DispatchResult<()>,
    ) -> DispatchResult {
        self.snapshot.cancel.check()?;
        let directory = self
            .directory
            .as_deref()
            .map(directory_key)
            .transpose()
            .map_err(|_| super::invalid("Invalid history directory"))?
            .map(PathBuf::from);
        if self.apply {
            let mut counts = ScopeCounts::new();
            let mut statuses = Vec::new();
            for (agent, root) in &self.sources {
                let mut saved = false;
                let source = self
                    .prepare(*agent, root.clone(), directory.as_deref(), |file| {
                        save(file, &mut counts)?;
                        saved = true;
                        Ok(())
                    })
                    .map_err(|error| partial_import(error, &counts))?;
                // Even empty imports must validate the snapshot and target scopes.
                if !saved {
                    save(ImportBatch::default(), &mut counts)
                        .map_err(|error| partial_import(error, &counts))?;
                }
                statuses.push(source.status);
            }
            return Ok(import_result(counts, &statuses));
        }
        let reads = self.sources.iter().map(|(agent, root)| {
            self.prepare(
                *agent,
                root.clone(),
                directory.as_deref(),
                |_| unreachable!(),
            )
            .map(|source| (*agent, source))
        });
        let value = self.scan(reads)?;
        self.snapshot.cancel.check()?;
        Ok(value)
    }

    fn scan(
        &self,
        reads: impl Iterator<Item = DispatchResult<(CaptureAgent, PreparedSource)>>,
    ) -> DispatchResult {
        let mut sources = Vec::new();
        let mut rows = BTreeMap::<String, Value>::new();
        for read in reads {
            let (agent, prepared) = read?;
            self.snapshot.cancel.check()?;
            for DirectoryGroup {
                directory,
                sessions,
                suggestion,
            } in prepared.groups
            {
                self.snapshot.cancel.check()?;
                let format = |time: DateTime<FixedOffset>| {
                    time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
                };
                let group = json!({"key":group_key(&self.keys, agent, &directory), "source":agent.source(),
                    "sessions":sessions.count, "firstAt":format(sessions.first), "lastAt":format(sessions.last)});
                let row = rows.entry(directory.clone()).or_insert_with(
                    || json!({"directory":directory,"suggestion":suggestion,"groups":[]}),
                );
                if row["suggestion"] != suggestion {
                    row["suggestion"] = json!({"scopeId":null,"reason":"mixed"});
                }
                row["groups"]
                    .as_array_mut()
                    .expect("group list")
                    .push(group);
            }
            sources.push(prepared.status);
        }
        let rows: Vec<_> = rows.into_values().collect();
        Ok(
            json!({"version":3,"configRevision":self.snapshot.revision,"scopes":self.permissions,"sources":sources,"rows":rows}),
        )
    }
}

fn partial_import(mut error: DispatchError, counts: &ScopeCounts) -> DispatchError {
    let mut total = Counts::default();
    for count in counts.values() {
        total.merge(&count.0);
    }
    let total = total.0;
    let rows = total.saved + total.duplicates + total.conflicts + total.invalid;
    if rows > 0 {
        let values = error.values.get_or_insert_with(|| Box::new(json!({})));
        values["confirmedRows"] = json!(rows);
        values["confirmedSaved"] = json!(total.saved);
    }
    error
}

fn import_result(counts: ScopeCounts, statuses: &[Value]) -> Value {
    let scopes: Vec<_> = counts
        .into_iter()
        .map(|(scope, counts)| {
            let mut value = counts.value();
            value["scopeId"] = json!(scope.to_string());
            value
        })
        .collect();
    json!({"version":3,"scopes":scopes,"sources":statuses})
}

fn read_source(
    input: &reader::Input,
    directory_filter: Option<&Path>,
    mappings: Option<&HashMap<String, ScopeId>>,
    environment_id: memnive_core::EnvironmentId,
    cancel: &Cancel,
    mut save: impl FnMut(ImportBatch) -> DispatchResult<()>,
) -> DispatchResult<(Batch, bool, BTreeMap<String, usize>)> {
    let directory = |cwd: &str| -> reader::Result<Option<String>> {
        let path = directory_key(Path::new(cwd)).map_err(|_| "RECORD_INVALID")?;
        Ok(directory_filter
            .is_none_or(|root| {
                input
                    .capture
                    .inherits_directory(input.agent, root, Path::new(&path))
            })
            .then_some(path))
    };
    let target = |cwd: &str| -> reader::Result<Option<ScopeId>> {
        Ok(directory(cwd)?.and_then(|path| {
            mappings?
                .get(&group_key(&input.keys, input.agent, &path))
                .copied()
        }))
    };
    let mut found = false;
    let mut issues = BTreeMap::<String, usize>::new();
    let mut batch = Batch::default();
    let mut file = ImportBatch::default();
    let mut scope = None;
    let mut save_error = None;
    let receive = |mut message: Value| {
        match message["type"].as_str() {
            Some("source") => found = true,
            Some("file") if mappings.is_some() => {
                file = ImportBatch::default();
                scope = target(message["directory"].as_str().expect("reader directory"))?;
            }
            Some("count") if message["name"] == "files" => file = ImportBatch::default(),
            Some("count") if message["name"] == "processedFiles" => {
                // Only emitted after forget filtering and both prefix checks.
                // Wait for the database before admitting another file.
                if (!file.saves.is_empty() || !file.agy_events.is_empty())
                    && let Err(error) = save(std::mem::take(&mut file))
                {
                    save_error = Some(error);
                    return Err("DB_FAILED".into());
                }
            }
            Some("issue") => {
                *issues
                    .entry(
                        reason::normalize(message["reason"].as_str().expect("reader issue")).into(),
                    )
                    .or_default() += 1;
            }
            Some("session") => {
                let cwd = message["directory"].as_str().expect("reader directory");
                match directory(cwd) {
                    Ok(Some(path)) => {
                        let started = message["startedAt"]
                            .as_str()
                            .expect("reader timestamp")
                            .parse()
                            .map_err(|_| "TIMESTAMP_INVALID")?;
                        let range = batch.sessions.entry(path).or_insert(SessionRange {
                            count: 0,
                            first: started,
                            last: started,
                        });
                        range.count += 1;
                        range.first = range.first.min(started);
                        range.last = range.last.max(started);
                    }
                    Ok(None) => {}
                    Err(reason) => *issues.entry(reason).or_default() += 1,
                }
            }
            Some("chunk") => {
                let Some(scope) = scope else { return Ok(()) };
                let chunk: Chunk =
                    serde_json::from_value(message["chunk"].take()).map_err(|_| "READER_FAILED")?;
                let save = SaveInput {
                    environment_id,
                    time_zone: None,
                    scope_id: scope,
                    speaker: Some(chunk.speaker),
                    body: chunk.content,
                    source_tag: Some(input.agent.source().into()),
                    occurred_at: records::time(&message["observedAt"])
                        .map_err(|_| "TIMESTAMP_INVALID")?,
                    conversation_id: Some(
                        conversation(&chunk.session).map_err(|_| "READER_FAILED")?,
                    ),
                    dedupe_key: Some(dedupe_key(&chunk.session, &chunk.event, chunk.index)),
                };
                if input.agent == CaptureAgent::Agy {
                    if chunk.index == 0 {
                        file.agy_events.push(AgyEvent {
                            chunks: Vec::with_capacity(chunk.total),
                            next_key: dedupe_key(&chunk.session, &chunk.event, chunk.total),
                        });
                    }
                    file.agy_events
                        .last_mut()
                        .expect("reader event starts at zero")
                        .chunks
                        .push(save);
                } else {
                    file.saves.push(save);
                }
            }
            _ => {}
        }
        Ok(())
    };
    let read = if mappings.is_some() {
        reader::read_fresh(input, cancel, |cwd| Ok(target(cwd)?.is_some()), receive)
    } else {
        reader::list_sessions(input, cancel, receive)
    };
    if let Some(error) = save_error {
        return Err(error);
    }
    cancel.check()?;
    if let Err(cause) = read {
        // A failed scan discards its rows. An import retains completed files
        // and reports the interruption through the source's issues.
        found &= mappings.is_some();
        *issues.entry(reason::normalize(&cause).into()).or_default() += 1;
        batch = Batch::default();
    }
    Ok((batch, found, issues))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_import_rechecks_its_request_scope_pair_revision_and_database() {
        use crate::{
            keys::MemoryKeyStore,
            platform::{PlatformPaths, config},
        };

        for (change, code) in [
            ("cancel", "CANCELLED"),
            ("scope", "NOT_FOUND"),
            ("pair", "INVALID_ARGUMENT"),
            ("revision", "CONFLICT"),
            ("generation", "CONFLICT"),
            ("deletion", "CONFLICT"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let paths = PlatformPaths::for_home(root.path()).unwrap();
            MemoryKeyStore::for_home(root.path())
                .unwrap()
                .ensure_base_keys()
                .unwrap();
            let mut dispatcher = CoreDispatcher::new(&paths, Storage::open(&paths));
            let token = Cancel::new();
            dispatcher.begin_request(token.clone(), None);
            let scope = dispatcher
                .core()
                .unwrap()
                .create_scope("logs", &[], &[], &token)
                .unwrap();
            let mut config = dispatcher.config().unwrap();
            config.scope_permissions.insert(
                scope.to_string(),
                config::ScopePermission {
                    capture_epoch: None,
                    log_of: Some(
                        dispatcher
                            .core()
                            .unwrap()
                            .create_scope("main", &[], &[], &Cancel::new())
                            .unwrap(),
                    ),
                    allow_capture: false,
                    allow_generation: false,
                    allow_embedding: false,
                },
            );
            dispatcher
                .prepare_config(&mut config)
                .unwrap()
                .commit()
                .unwrap();
            let plan = dispatcher
                .prepare_history(
                    "admin.history.import",
                    &json!({
                        "version": 3, "expectedConfigRevision":config.revision,
                        "mappings":{("a".repeat(64)):scope.to_string()}
                    }),
                )
                .unwrap();
            // Other requests may have installed a different dispatcher cancellation token.
            dispatcher.begin_request(Cancel::new(), None);
            let batch = ImportBatch {
                saves: vec![SaveInput {
                    environment_id: dispatcher.environment_id().unwrap(),
                    time_zone: None,
                    scope_id: scope,
                    body: "queued".into(),
                    speaker: None,
                    source_tag: None,
                    occurred_at: None,
                    conversation_id: None,
                    dedupe_key: None,
                }],
                ..Default::default()
            };
            let result = plan.save(
                &mut |request| {
                    match change {
                        "cancel" => token.cancel(),
                        "deletion" => drop(dispatcher.work.record_deletion()),
                        "scope" => {
                            dispatcher
                                .core()
                                .unwrap()
                                .delete_scope(scope, &Cancel::new())
                                .unwrap();
                        }
                        "pair" => {
                            config.scope_permissions.remove(&scope.to_string());
                            config::prepare_save(&paths.root.join("config.json"), &config)
                                .unwrap()
                                .commit()
                                .unwrap();
                        }
                        "revision" => {
                            dispatcher
                                .prepare_config(&mut config)
                                .unwrap()
                                .commit()
                                .unwrap();
                        }
                        "generation" => {
                            dispatcher.close_core();
                            dispatcher.reopen_core();
                        }
                        _ => unreachable!(),
                    }
                    request.execute(&dispatcher);
                    Ok(())
                },
                batch,
                &mut ScopeCounts::new(),
            );
            assert_eq!(
                result.expect_err("stale work must be rejected").code,
                code,
                "{change}"
            );
            if change != "scope" {
                let records = dispatcher
                    .core()
                    .unwrap()
                    .export_memories(scope, 1, None, &Cancel::new())
                    .unwrap();
                assert!(records.memories.is_empty(), "{change}");
            }
        }
    }

    #[test]
    fn import_releases_each_verified_file_and_stops_on_save_error() {
        let home = tempfile::tempdir().unwrap();
        let core = Core::open(home.path().join("db")).unwrap();
        let cancel = Cancel::new();
        let scope = core.create_scope("logs", &[], &[], &cancel).unwrap();
        let environment_id = crate::worker::environment::register_test_device(&core, home.path());
        let cwd = directory_key(home.path()).unwrap();
        let input = reader::Input {
            agent: CaptureAgent::Codex,
            root: home.path().into(),
            now: 1800000000000,
            capture: Default::default(),
            keys: Keys {
                fingerprint: [1; 32],
                redaction: [2; 32],
            },
        };
        let mappings = HashMap::from([(group_key(&input.keys, input.agent, &cwd), scope)]);
        let time = "2000-01-01T00:00:00Z";
        for i in 0..3 {
            let rows = [
                json!({"type":"session_meta","payload":{"id":"session","cwd":cwd,"timestamp":time,"source":"cli","originator":"codex-tui"}}),
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}),
                json!({"type":"event_msg","timestamp":time,"payload":{"type":"user_message","message":format!("question {i}")}}),
                json!({"type":"event_msg","timestamp":time,"payload":{"type":"task_complete","turn_id":"t"}}),
            ];
            std::fs::write(
                home.path().join(format!("{i}.jsonl")),
                rows.map(|row| format!("{row}\n")).concat(),
            )
            .unwrap();
        }
        let mut calls = 0;
        let mut counts = ScopeCounts::new();
        let result = read_source(
            &input,
            None,
            Some(&mappings),
            environment_id,
            &cancel,
            |batch| {
                assert_eq!(batch.saves.len(), 1);
                calls += 1;
                if calls == 2 {
                    return Err(conflict("changed"));
                }
                batch.save(&core, &cancel, &mut counts)
            },
        );
        let error = partial_import(result.err().unwrap(), &counts);
        assert_eq!(error.code, "CONFLICT");
        assert_eq!(
            *error.values.unwrap(),
            json!({"confirmedRows":1,"confirmedSaved":1})
        );
        assert_eq!(calls, 2);
        assert_eq!(
            core.export_memories(scope, 10, None, &cancel)
                .unwrap()
                .memories
                .len(),
            1
        );
    }
}
