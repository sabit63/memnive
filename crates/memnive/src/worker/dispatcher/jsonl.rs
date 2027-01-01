use super::transfer::{self, Call};
use super::{
    CoreDispatcher, DispatchError, DispatchResult, conflict,
    connection::{Connection, id},
    denied,
    imports::Counts,
    invalid, not_found, reason, records,
};
use crate::{dashboard_staging::Store, encoding, platform};
use memnive_core::{
    Cancel, Core, EnvironmentId, EnvironmentInfo, InputId, SaveInput, SaveManyOutcome, ScopeId,
};
use memnive_protocol::contract;
use memnive_protocol::relay::{
    Environment, ImportCounts, ImportOutcome, Page, Transfer, TransferReply,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    path::Path,
    sync::LazyLock,
};

const CHUNK_ROWS: usize = 128;
const CHUNK_BYTES: usize = 4 * 1024 * 1024;
const FORMAT: &str = "memnive-memory-jsonl";
const MAX_LINE: u64 = 8 * 1024 * 1024;
static ROW: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    contract::compile(
        serde_json::from_str(include_str!(
            "../../../../../contracts/generated/admin-data/memory-row.schema.v1.json"
        ))
        .expect("bundled JSONL row schema"),
    )
});

static ENVIRONMENT_ROW: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    contract::compile(
        serde_json::from_str(include_str!(
            "../../../../../contracts/generated/admin-data/environment-row.schema.v1.json"
        ))
        .expect("bundled JSONL Environment row schema"),
    )
});

impl CoreDispatcher<'_> {
    pub(super) fn data(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        if method == "admin.data.export" {
            let scope: ScopeId = id(&input["scopeId"]);
            if !connection.global_admin && connection.dashboard_scope != Some(scope) {
                return Err(denied());
            }
            let destination = Path::new(
                input["destination"]
                    .as_str()
                    .expect("validated destination"),
            );
            if !destination.is_absolute() {
                return Err(invalid("destination must be an absolute path"));
            }
            return self.export_jsonl(scope, destination);
        }
        let source = Path::new(input["source"].as_str().expect("validated source"));
        if !source.is_absolute() {
            return Err(invalid("source must be an absolute path"));
        }
        self.import_jsonl(input, connection, source)
    }

    fn export_jsonl(&self, scope: ScopeId, destination: &Path) -> DispatchResult {
        let core = self.core()?;
        write_export(
            &self.stages,
            &self.cancel,
            scope,
            destination,
            |after| page(core, scope, after, 16, &self.cancel),
            |used| environments(core, &self.cancel, used),
        )
    }

    fn import_jsonl(
        &self,
        input: &Value,
        connection: &Connection,
        source: &Path,
    ) -> DispatchResult {
        let core = self.core()?;
        let mappings = input["scopeMappings"]
            .as_object()
            .expect("validated mappings");
        let scopes = self.work_scopes()?;
        for destination in mappings.values() {
            let scope: ScopeId = id(destination);
            if !connection.global_admin && connection.dashboard_scope != Some(scope) {
                return Err(denied());
            }
            if !scopes.iter().any(|item| item.id == scope) {
                return Err(not_found());
            }
        }
        let file = if source.parent() == Some(self.stages.root.as_path()) {
            platform::read_private_file(source)
        } else {
            open_source(source)
        }
        .map_err(|error| unreadable(&error))?;
        let dry_run = input["dryRun"] == true;
        let redact = self.redactor()?;
        let deletions = self.work.deletions();
        let mut counts = Counts::default();
        import_rows(
            &mut BufReader::new(file),
            mappings,
            &self.cancel,
            dry_run,
            &redact,
            |environments| {
                let registered = register_missing(core, environments, &self.cancel);
                self.forget_environment_labels();
                registered
            },
            |chunk| {
                let _delivery = (!dry_run)
                    .then(|| self.lock_import(deletions))
                    .transpose()?;
                if save_chunk(core, &self.cancel, chunk, &mut counts)? {
                    self.work.wake_lanes();
                }
                Ok(())
            },
        )?;
        let mut result = counts.value();
        result["status"] = json!(if dry_run { "planned" } else { "imported" });
        Ok(result)
    }
}

fn page(
    core: &Core,
    scope: ScopeId,
    after: Option<i64>,
    limit: u32,
    cancel: &Cancel,
) -> DispatchResult<Page> {
    let page = core.export_memories(
        scope,
        limit,
        after.map(memnive_core::ExportPosition::from_i64),
        cancel,
    )?;
    let mut rows = Vec::new();
    for record in page.memories {
        cancel.check()?;
        let mut row = json!({
            "scopeId":scope.to_string(), "attributes":records::attributes(&record.attributes),
            "body":record.body,
        });
        let environment_id = record.attributes.environment_id;

        row["attributes"]["environmentId"] = json!(environment_id.to_string());
        records::optional(
            &mut row,
            "conversationId",
            record
                .attributes
                .conversation_id
                .map(|id| json!(id.to_string())),
        );

        rows.push(row);
    }
    Ok(Page {
        rows,
        next: page.next.map(memnive_core::ExportPosition::to_i64),
    })
}

fn environments(
    core: &Core,
    cancel: &Cancel,
    used: &BTreeSet<EnvironmentId>,
) -> DispatchResult<Vec<Value>> {
    core.list_environments(cancel)?
        .into_iter()
        .filter(|env| used.contains(&env.id))
        .map(|env| {
            let latest = env.history.last().ok_or_else(DispatchError::internal)?;
            Ok(json!({
                "kind":"environment","environmentId":env.id.to_string(),
                "name":latest.info.name,"os":latest.info.os,"osVersion":latest.info.os_version
            }))
        })
        .collect()
}

fn write_export(
    stages: &Store,
    cancel: &Cancel,
    scope: ScopeId,
    destination: &Path,
    mut fetch: impl FnMut(Option<i64>) -> DispatchResult<Page>,
    declarations: impl FnOnce(&BTreeSet<EnvironmentId>) -> DispatchResult<Vec<Value>>,
) -> DispatchResult {
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("Invalid JSONL destination"))?;
    let mut temporary = stages
        .export_tempfile(parent)
        .map_err(|error| file_error(&error))?;
    let mut output = BufWriter::new(temporary.as_file_mut());
    let mut hash = Sha256::new();
    let mut bytes = write_line(&mut output, Some(&mut hash), &header())?;
    // Spool once so declarations precede exactly the Memories in this export.
    let mut spool = stages
        .export_tempfile(parent)
        .map_err(|error| file_error(&error))?;
    let mut memories = BufWriter::new(spool.as_file_mut());
    let mut used = BTreeSet::new();
    let mut after = None;
    let mut count = 0;
    loop {
        let page = fetch(after)?;
        for row in page.rows {
            cancel.check()?;
            if !ROW.is_valid(&row) {
                return Err(DispatchError::internal());
            }
            used.insert(id::<EnvironmentId>(&row["attributes"]["environmentId"]));
            bytes += write_line(&mut memories, None, &row)?;
            count += 1;
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    memories.flush().map_err(|e| file_error(&e))?;
    drop(memories);
    for row in declarations(&used)? {
        if !ENVIRONMENT_ROW.is_valid(&row) {
            return Err(DispatchError::internal());
        }
        if used.remove(&id(&row["environmentId"])) {
            bytes += write_line(&mut output, Some(&mut hash), &row)?;
        }
    }
    if !used.is_empty() {
        return Err(DispatchError::internal());
    }
    spool.rewind().map_err(|e| file_error(&e))?;
    let mut buffer = [0; 16 * 1024];
    loop {
        cancel.check()?;
        let len = spool.read(&mut buffer).map_err(|e| file_error(&e))?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
        output
            .write_all(&buffer[..len])
            .map_err(|e| file_error(&e))?;
    }
    bytes += write_line(&mut output, None, &footer(count, hash))?;
    output.flush().map_err(|error| file_error(&error))?;
    drop(output);
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| file_error(&error))?;
    cancel.check()?;
    temporary
        .persist_noclobber(platform::long_path(destination).map_err(|error| file_error(&error))?)
        .map_err(|error| file_error(&error.error))?;
    Ok(json!({"status":"exported","scopeId":scope.to_string(),"recordCount":count,"bytes":bytes}))
}

pub(super) fn export(
    stages: &Store,
    cancel: &Cancel,
    scope: ScopeId,
    destination: &Path,
    call: &Call<'_>,
) -> DispatchResult {
    write_export(
        stages,
        cancel,
        scope,
        destination,
        |after| {
            let TransferReply::Export { page } = call(Transfer::Export { after })? else {
                return Err(DispatchError::internal());
            };
            if page.next.is_some() && (page.next <= after || page.rows.is_empty())
                || page.rows.iter().any(|r| r["scopeId"] != scope.to_string())
            {
                return Err(DispatchError::internal());
            }
            Ok(page)
        },
        |used| {
            let mut all = Vec::new();
            for ids in used
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .chunks(CHUNK_ROWS)
            {
                let TransferReply::Environments { rows } =
                    call(Transfer::Environments { ids: ids.to_vec() })?
                else {
                    return Err(DispatchError::internal());
                };
                all.extend(rows);
            }
            Ok(all)
        },
    )
}

pub(super) fn import(
    paths: &platform::PlatformPaths,
    input: &Value,
    cancel: &Cancel,
    call: &Call<'_>,
) -> DispatchResult {
    let source = Path::new(input["source"].as_str().expect("validated source"));
    let file = if source.parent() == Some(paths.root.join("run/dashboard").as_path()) {
        platform::read_private_file(source)
    } else {
        open_source(source)
    }
    .map_err(|e| unreadable(&e))?;
    let dry = input["dryRun"] == true;
    let redact = super::write::redactor(&paths.home)?;
    let mut counts = Counts::default();
    import_rows(
        &mut BufReader::new(file),
        input["scopeMappings"]
            .as_object()
            .expect("validated mappings"),
        cancel,
        dry,
        &redact,
        |envs| {
            let mut batch = Vec::new();
            for (id, info) in envs {
                batch.push(Environment {
                    id: id.to_string(),
                    name: info.name.clone(),
                    os: info.os.clone(),
                    os_version: info.os_version.clone(),
                });
                if batch.len() == CHUNK_ROWS {
                    call(Transfer::Register {
                        environments: std::mem::take(&mut batch),
                    })?;
                }
            }
            if !batch.is_empty() {
                call(Transfer::Register {
                    environments: batch,
                })?;
            }
            Ok(())
        },
        |chunk| {
            transfer::send_rows(
                chunk
                    .iter()
                    .map(|(id, save)| transfer::row(save, id.to_string())),
                |rows| {
                    let TransferReply::Imported { outcomes } = call(Transfer::Import {
                        rows,
                        destination: None,
                    })?
                    else {
                        return Err(DispatchError::internal());
                    };
                    counts.merge(&ImportCounts::from_outcomes(&outcomes));
                    Ok(())
                },
            )
        },
    )?;
    let mut result = counts.value();
    result["status"] = json!(if dry { "planned" } else { "imported" });
    Ok(result)
}

impl CoreDispatcher<'_> {
    pub(super) fn jsonl_transfer(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
        action: Transfer,
    ) -> DispatchResult<TransferReply> {
        let core = self.core()?;
        let cancel = &self.cancel;
        if method == "admin.data.export" {
            let scope = id(&input["scopeId"]);
            if !connection.global_admin && connection.dashboard_scope != Some(scope) {
                return Err(denied());
            }
            if connection.deletions_at_open != self.work.deletions() {
                return Err(conflict("Data was deleted during export"));
            }
            return match action {
                Transfer::Inspect => Ok(TransferReply::Ready),
                Transfer::Environments { ids } if ids.len() <= CHUNK_ROWS => {
                    let used = ids
                        .iter()
                        .map(|id| id.parse().map_err(|_| invalid("Invalid Environment")))
                        .collect::<DispatchResult<_>>()?;
                    Ok(TransferReply::Environments {
                        rows: environments(core, cancel, &used)?,
                    })
                }
                Transfer::Export { after } => {
                    // ExportPosition is opaque. Advance only past rows that fit on the wire.
                    let mut next = after;
                    let mut bytes = 0;
                    let mut rows = Vec::new();
                    while rows.len() < CHUNK_ROWS {
                        let one = page(core, scope, next, 1, cancel)?;
                        let Some(row) = one.rows.into_iter().next() else {
                            next = None;
                            break;
                        };
                        let len = serde_json::to_vec(&row)?.len() + 1;
                        if !rows.is_empty() && bytes + len > CHUNK_BYTES {
                            break;
                        }
                        rows.push(row);
                        next = one.next;
                        bytes += len;
                        if next.is_none() || bytes >= CHUNK_BYTES {
                            break;
                        }
                    }
                    Ok(TransferReply::Export {
                        page: Page { rows, next },
                    })
                }
                _ => Err(denied()),
            };
        }
        if !connection.global_admin {
            return Err(denied());
        }
        let with_progress = |mut error: DispatchError| {
            error.values = Some(Box::new(
                json!({"confirmedSaved":connection.upload_saved.get()}),
            ));
            error
        };
        let _delivery = self
            .lock_import(connection.deletions_at_open)
            .map_err(with_progress)?;
        let scopes = self.work_scopes()?;
        let targets: BTreeSet<ScopeId> = input["scopeMappings"]
            .as_object()
            .expect("validated mappings")
            .values()
            .map(id)
            .collect();
        // Uploads carry the reviewed destination. Hold its permissions stable
        // through save_rows, including when a transfer spans multiple batches.
        let _permissions = if let Transfer::Import {
            destination: Some(expected),
            ..
        } = &action
        {
            let guard = self.work.config_snapshot();
            let scope: ScopeId = expected.scope_id.parse().map_err(|_| denied())?;
            let permission = self.config()?.scope_permission(scope);
            if targets.len() != 1
                || !targets.contains(&scope)
                || !scopes.iter().any(|s| s.id == scope)
                || permission.allow_generation != expected.allow_generation
                || permission.allow_embedding != expected.allow_embedding
            {
                return Err(with_progress(conflict("Upload destination changed")));
            }
            Some(guard)
        } else {
            None
        };
        if targets
            .iter()
            .any(|target| !scopes.iter().any(|scope| scope.id == *target))
        {
            return Err(not_found());
        }
        match action {
            Transfer::Inspect => Ok(TransferReply::Ready),
            _ if input["dryRun"] == true => Err(denied()),
            Transfer::Register { environments } => {
                let envs = environments
                    .into_iter()
                    .map(|env| {
                        Ok((
                            env.id.parse().map_err(|_| invalid("Invalid Environment"))?,
                            EnvironmentInfo {
                                name: env.name,
                                os: env.os,
                                os_version: env.os_version,
                            },
                        ))
                    })
                    .collect::<DispatchResult<_>>()?;
                let result = register_missing(core, &envs, cancel);
                self.forget_environment_labels();
                result?;
                Ok(TransferReply::Registered)
            }
            Transfer::Import { rows, .. } => {
                let chunk = rows
                    .into_iter()
                    .map(|row| {
                        let scope = row.scope.parse().map_err(|_| denied())?;
                        if !targets.contains(&scope) {
                            return Err(denied());
                        }
                        let original: InputId =
                            row.key.parse().map_err(|_| invalid("Invalid Memory ID"))?;
                        let key = format!("memnive-jsonl:{scope}:{original}").into_bytes();
                        Ok((original, transfer::save(row, scope, key)?))
                    })
                    .collect::<DispatchResult<Vec<_>>>()?;
                let (saved, results) = save_rows(core, cancel, &chunk)?;
                if saved {
                    self.work.wake_lanes();
                }
                let outcomes = results
                    .into_iter()
                    .map(|result| match result {
                        SaveManyOutcome::Saved(_) => ImportOutcome::Saved,
                        SaveManyOutcome::Duplicate(_) => ImportOutcome::Duplicate,
                        SaveManyOutcome::Conflict => ImportOutcome::Conflict,
                        SaveManyOutcome::Invalid(error) => {
                            ImportOutcome::Invalid(error.to_string())
                        }
                    })
                    .collect::<Vec<_>>();
                let saved = ImportCounts::from_outcomes(&outcomes).saved;
                connection
                    .upload_saved
                    .set(connection.upload_saved.get() + saved);
                Ok(TransferReply::Imported { outcomes })
            }
            _ => Err(denied()),
        }
    }
}

fn register_missing(
    core: &Core,
    environments: &BTreeMap<EnvironmentId, EnvironmentInfo>,
    cancel: &Cancel,
) -> DispatchResult<()> {
    let existing: BTreeSet<_> = core
        .list_environments(cancel)?
        .into_iter()
        .map(|env| env.id)
        .collect();
    for (&id, info) in environments {
        if !existing.contains(&id) {
            core.register_environment(id, info, cancel)?;
        }
    }
    Ok(())
}

fn import_rows(
    source: &mut (impl BufRead + Seek),
    mappings: &Map<String, Value>,
    cancel: &Cancel,
    dry_run: bool,
    redact: &impl Fn(&str) -> String,
    register: impl FnOnce(&BTreeMap<EnvironmentId, EnvironmentInfo>) -> DispatchResult<()>,
    mut save: impl FnMut(&[(InputId, SaveInput)]) -> DispatchResult<()>,
) -> DispatchResult<()> {
    let mut validation = JsonlReader::new(source, mappings, cancel)?;
    // Check each prefix before committing so an in-place edit between passes
    // cannot introduce unvalidated data. A chunk adds only 32 bytes.
    let mut hashes = Vec::new();
    while let Some(hash) = validation.read_chunk(|_| {})? {
        hashes.push(hash);
    }
    if dry_run {
        return Ok(());
    }
    register(&validation.environments)?;
    source.rewind().map_err(|error| unreadable(&error))?;
    let mut verified = JsonlReader::new(source, mappings, cancel)?;
    let mut expected = hashes.into_iter();
    let mut chunk = Vec::with_capacity(CHUNK_ROWS);
    while let Some(hash) = verified.read_chunk(|row| chunk.push(row.into_save(redact)))? {
        if expected.next() != Some(hash) {
            return Err(source_changed(
                verified.environments.len() + verified.count + 1,
            ));
        }
        cancel.check()?;
        save(&chunk)?;
        chunk.clear();
    }
    if expected.next().is_some() {
        return Err(source_changed(
            verified.environments.len() + verified.count + 2,
        ));
    }
    Ok(())
}

/// Returns whether a chunk needed saving. A row whose original Memory is still in
/// the target Scope counts as a duplicate, so importing it back adds nothing.
fn save_chunk(
    core: &Core,
    cancel: &Cancel,
    chunk: &[(InputId, SaveInput)],
    counts: &mut Counts,
) -> DispatchResult<bool> {
    let (saved, outcomes) = save_rows(core, cancel, chunk)?;
    counts.add(outcomes);
    Ok(saved)
}

// Keep the input order even when only a subset reaches save_many.
fn save_rows(
    core: &Core,
    cancel: &Cancel,
    chunk: &[(InputId, SaveInput)],
) -> DispatchResult<(bool, Vec<SaveManyOutcome>)> {
    let mut outcomes = Vec::with_capacity(chunk.len());
    let mut fresh = Vec::new();
    let mut positions = Vec::new();
    for (original, save) in chunk {
        if core.get(save.scope_id, *original, cancel)?.is_none() {
            positions.push(outcomes.len());
            fresh.push(save.clone());
        }
        outcomes.push(SaveManyOutcome::Duplicate(*original));
    }
    if !fresh.is_empty() {
        let results = core.save_many(&fresh, cancel)?;
        if results.len() != positions.len() {
            return Err(DispatchError::internal());
        }
        for (index, outcome) in positions.into_iter().zip(results) {
            outcomes[index] = outcome;
        }
    }
    Ok((!fresh.is_empty(), outcomes))
}

fn source_changed(number: usize) -> DispatchError {
    row_error(
        "JSONL_FOOTER_MISMATCH",
        "JSONL file changed during import",
        number,
        "",
    )
}

struct MappedRow {
    memory: Value,
    scope: ScopeId,
    occurred_at: Option<i64>,
}

impl MappedRow {
    fn into_save(self, redact: &impl Fn(&str) -> String) -> (InputId, SaveInput) {
        let attributes = &self.memory["attributes"];
        let original_id: InputId = id(&attributes["inputId"]);
        let save = SaveInput {
            scope_id: self.scope,
            environment_id: id(&attributes["environmentId"]),
            time_zone: attributes["savedTimeZone"].as_str().map(str::to_owned),
            body: redact(self.memory["body"].as_str().expect("validated body")),
            source_tag: attributes["sourceTag"].as_str().map(redact),
            speaker: attributes["speaker"].as_str().map(str::to_owned),
            occurred_at: self.occurred_at,
            conversation_id: self.memory.get("conversationId").map(id),
            dedupe_key: Some(format!("memnive-jsonl:{}:{original_id}", self.scope).into_bytes()),
        };
        (original_id, save)
    }
}

struct JsonlReader<'a, R> {
    source: &'a mut R,
    mappings: &'a Map<String, Value>,
    cancel: &'a Cancel,
    line: Vec<u8>,
    hash: Sha256,
    count: usize,
    finished: bool,
    environments: BTreeMap<EnvironmentId, EnvironmentInfo>,
    pending: Option<Value>,
}

impl<'a, R: BufRead> JsonlReader<'a, R> {
    fn new(
        source: &'a mut R,
        mappings: &'a Map<String, Value>,
        cancel: &'a Cancel,
    ) -> DispatchResult<Self> {
        let mut line = Vec::new();
        let first = read_line(source, &mut line, 1)?.unwrap_or(Value::Null);
        check_record(
            &first,
            &header(),
            1,
            "JSONL_HEADER_INVALID",
            "Invalid JSONL header",
        )?;
        let mut hash = Sha256::new();
        hash.update(&line);
        let mut environments = BTreeMap::new();
        let pending = loop {
            cancel.check()?;
            let number = environments.len() + 2;
            let row = read_line(source, &mut line, number)?;
            let Some(row) = row else {
                break None;
            };
            if row["kind"] != "environment" {
                break Some(row);
            }
            validate_row(&ENVIRONMENT_ROW, &row, number)?;
            let info = EnvironmentInfo {
                name: row["name"].as_str().expect("validated name").into(),
                os: row["os"].as_str().expect("validated OS").into(),
                os_version: row["osVersion"]
                    .as_str()
                    .expect("validated OS version")
                    .into(),
            };
            if environments
                .insert(id(&row["environmentId"]), info)
                .is_some()
            {
                return Err(invalid_row(number, "/environmentId"));
            }
            hash.update(&line);
        };
        Ok(Self {
            environments,
            pending,
            source,
            mappings,
            cancel,
            line,
            hash,
            count: 0,
            finished: false,
        })
    }

    fn read_chunk(&mut self, mut visit: impl FnMut(MappedRow)) -> DispatchResult<Option<[u8; 32]>> {
        let mut bytes = 0;
        let mut rows = 0;
        while !self.finished && rows < CHUNK_ROWS && bytes < CHUNK_BYTES {
            self.cancel.check()?;
            let number = self.environments.len() + self.count + 2;
            let row = match self.pending.take() {
                Some(row) => Some(row),
                None => read_line(self.source, &mut self.line, number)?,
            }
            .ok_or_else(|| {
                row_error("JSONL_FOOTER_MISMATCH", "Missing JSONL footer", number, "")
            })?;
            if row["kind"] == "footer"
                || (row.get("scopeId").is_none()
                    && (row.get("recordCount").is_some() || row.get("sha256").is_some()))
            {
                check_record(
                    &row,
                    &footer(self.count, self.hash.clone()),
                    number,
                    "JSONL_FOOTER_MISMATCH",
                    "JSONL footer or SHA-256 does not match",
                )?;
                if !self
                    .source
                    .fill_buf()
                    .map_err(|error| unreadable(&error))?
                    .is_empty()
                {
                    return Err(row_error(
                        "JSONL_FOOTER_MISMATCH",
                        "Unexpected data after JSONL footer",
                        number + 1,
                        "",
                    ));
                }
                self.finished = true;
            } else {
                let row = map_row(row, self.mappings, number)?;
                if !self
                    .environments
                    .contains_key(&id(&row.memory["attributes"]["environmentId"]))
                {
                    return Err(invalid_row(number, "/attributes/environmentId"));
                }
                self.hash.update(&self.line);
                bytes += self.line.len();
                rows += 1;
                self.count += 1;
                visit(row);
            }
        }
        Ok((rows > 0).then(|| self.hash.clone().finalize().into()))
    }
}

fn invalid_row(number: usize, pointer: &str) -> DispatchError {
    row_error(
        "JSONL_MEMORY_ROW_INVALID",
        "Invalid JSONL row",
        number,
        pointer,
    )
}

fn validate_row(schema: &jsonschema::Validator, row: &Value, number: usize) -> DispatchResult<()> {
    schema.validate(row).map_err(|error| {
        let path = error.instance_path();
        if let jsonschema::error::ValidationErrorKind::Required { property } = error.kind()
            && let Some(name) = property.as_str()
        {
            return invalid_row(number, path.join(name).as_str());
        }
        invalid_row(number, path.as_str())
    })
}

fn map_row(row: Value, mappings: &Map<String, Value>, number: usize) -> DispatchResult<MappedRow> {
    validate_row(&ROW, &row, number)?;
    let original = row["scopeId"].as_str().expect("validated original Scope");
    let scope = id(mappings.get(original).ok_or_else(|| {
        row_error(
            "JSONL_SCOPE_MAPPING_MISSING",
            "JSONL Scope mapping is missing",
            number,
            "/scopeId",
        )
    })?);
    let attributes = &row["attributes"];
    if attributes["speaker"]
        .as_str()
        .is_some_and(crate::redaction::contains_secret)
    {
        return Err(invalid_row(number, "/attributes/speaker"));
    }
    let occurred_at = records::time(&attributes["occurredAt"])
        .map_err(|_| invalid_row(number, "/attributes/occurredAt"))?;
    let saved_at = records::time(&attributes["savedAt"])
        .map_err(|_| invalid_row(number, "/attributes/savedAt"))?;
    Ok(MappedRow {
        memory: row,
        scope,
        occurred_at: occurred_at.or(saved_at),
    })
}

fn header() -> Value {
    json!({"kind":"header","format":FORMAT,"version":2})
}

fn footer(count: usize, hash: Sha256) -> Value {
    json!({"kind":"footer","recordCount":count,"sha256":encoding::hex(&hash.finalize())})
}

fn write_line(
    output: &mut impl Write,
    hash: Option<&mut Sha256>,
    value: &Value,
) -> DispatchResult<usize> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    if let Some(hash) = hash {
        hash.update(&line);
    }
    output
        .write_all(&line)
        .map_err(|error| file_error(&error))?;
    Ok(line.len())
}

fn unreadable(error: &io::Error) -> DispatchError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied => {
            reason(
                invalid("Could not read the JSONL file"),
                "JSONL_FILE_UNREADABLE",
            )
        }
        _ => DispatchError::internal(),
    }
}

fn row_error(
    code: &'static str,
    message: &'static str,
    number: usize,
    pointer: &str,
) -> DispatchError {
    let mut error = reason(invalid(message), code);
    error.values = Some(Box::new(json!({"line":number,"pointer":pointer})));
    error
}

fn check_record(
    actual: &Value,
    expected: &Value,
    number: usize,
    code: &'static str,
    message: &'static str,
) -> DispatchResult<()> {
    if actual == expected {
        return Ok(());
    }
    // Only keys from the expected header/footer may appear in diagnostics.
    let pointer = actual
        .as_object()
        .and_then(|fields| {
            expected
                .as_object()?
                .iter()
                .find(|(key, value)| fields.get(*key) != Some(value))
        })
        .map_or_else(String::new, |(key, _)| format!("/{key}"));
    Err(row_error(code, message, number, &pointer))
}

fn read_line(
    input: &mut impl BufRead,
    line: &mut Vec<u8>,
    number: usize,
) -> DispatchResult<Option<Value>> {
    line.clear();
    let bytes = input
        .take(MAX_LINE + 1)
        .read_until(b'\n', line)
        .map_err(|error| unreadable(&error))?;
    if bytes == 0 {
        return Ok(None);
    }
    if bytes as u64 > MAX_LINE || line.last() != Some(&b'\n') {
        return Err(row_error(
            "JSONL_LINE_INVALID",
            "JSONL line is too large or missing its newline",
            number,
            "",
        ));
    }
    serde_json::from_slice(line)
        .map(Some)
        .map_err(|_| row_error("JSONL_MALFORMED", "Malformed JSONL line", number, ""))
}

fn open_source(path: &Path) -> io::Result<File> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a JSONL file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a JSONL file",
        ));
    }
    Ok(file)
}

fn file_error(error: &io::Error) -> DispatchError {
    match error.kind() {
        io::ErrorKind::AlreadyExists => conflict("JSONL destination already exists"),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied => {
            invalid("JSONL file is unavailable")
        }
        _ => DispatchError::internal(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{platform::PlatformPaths, worker::storage::Storage};
    use std::{fs, io::Cursor};

    const SCOPE: &str = "42280352-8a99-45fc-89a2-fecbcb841f27";

    fn mappings() -> Map<String, Value> {
        Map::from_iter([(SCOPE.to_owned(), json!(SCOPE))])
    }

    fn memory(body: &str) -> Value {
        json!({"scopeId":SCOPE, "body":body,"attributes":{
            "inputId":SCOPE,"environmentId":SCOPE,"savedAt":"2000-01-02T00:00:00Z","savedTimeZone":"UTC"
        }})
    }

    fn fixture(rows: &[Value]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut hash = Sha256::new();
        write_line(&mut bytes, Some(&mut hash), &header()).unwrap();
        write_line(&mut bytes, Some(&mut hash), &json!({"kind":"environment","environmentId":SCOPE,"name":"Device","os":"Linux","osVersion":"1"})).unwrap();
        for row in rows {
            write_line(&mut bytes, Some(&mut hash), row).unwrap();
        }
        write_line(&mut bytes, None, &footer(rows.len(), hash)).unwrap();
        bytes
    }

    #[test]
    fn validates_the_last_row_before_saving_any_chunk() {
        let mut rows = vec![memory("first"); CHUNK_ROWS + 1];
        rows[CHUNK_ROWS]["attributes"]["savedAt"] = json!("invalid");
        let error = import_rows(
            &mut Cursor::new(fixture(&rows)),
            &mappings(),
            &Cancel::new(),
            false,
            &str::to_owned,
            |_| Ok(()),
            |_| panic!("invalid file must never reach save"),
        )
        .unwrap_err();
        assert_eq!(error.reason, Some("JSONL_MEMORY_ROW_INVALID"));
        assert_eq!(error.values.unwrap()["line"], CHUNK_ROWS + 3);
    }

    #[test]
    fn import_rejects_secret_speakers_and_out_of_range_dates_before_saving() {
        for (field, value) in [
            ("speaker", "sk-aaaaaaaaaaaaa"),
            ("occurredAt", "9999-12-31T23:59:59-01:00"),
        ] {
            let mut row = memory("row");
            row["attributes"][field] = json!(value);
            let error = import_rows(
                &mut Cursor::new(fixture(&[row])),
                &mappings(),
                &Cancel::new(),
                false,
                &str::to_owned,
                |_| panic!("invalid file must not register devices"),
                |_| panic!("invalid file must not save"),
            )
            .unwrap_err();
            assert_eq!(error.reason, Some("JSONL_MEMORY_ROW_INVALID"));
            assert_eq!(
                error.values.unwrap()["pointer"],
                format!("/attributes/{field}")
            );
        }
    }

    #[test]
    fn memory_must_reference_a_declared_environment() {
        let mut row = memory("row");
        row["attributes"]["environmentId"] = json!(uuid::Uuid::new_v4());
        let error = import_rows(
            &mut Cursor::new(fixture(&[row])),
            &mappings(),
            &Cancel::new(),
            false,
            &str::to_owned,
            |_| panic!("invalid file must not register devices"),
            |_| panic!("invalid file must not save"),
        )
        .unwrap_err();
        assert_eq!(error.reason, Some("JSONL_MEMORY_ROW_INVALID"));
        assert_eq!(
            *error.values.unwrap(),
            json!({"line":3,"pointer":"/attributes/environmentId"})
        );
    }

    #[test]
    fn imports_by_chunk_and_uses_the_original_display_time() {
        let mut rows = vec![memory("row"); CHUNK_ROWS + 1];
        rows[0]["attributes"]["occurredAt"] = json!("2000-01-01T00:00:00Z");
        let data = fixture(&rows);
        let mut lengths = Vec::new();
        import_rows(
            &mut Cursor::new(&data),
            &mappings(),
            &Cancel::new(),
            false,
            &str::to_owned,
            |_| Ok(()),
            |chunk| {
                lengths.push(chunk.len());
                assert_eq!(chunk.last().unwrap().1.occurred_at, Some(946_771_200_000));
                if lengths.len() == 1 {
                    assert_eq!(chunk[0].1.occurred_at, Some(946_684_800_000));
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(lengths, [CHUNK_ROWS, 1]);
        import_rows(
            &mut Cursor::new(&data),
            &mappings(),
            &Cancel::new(),
            true,
            &str::to_owned,
            |_| Ok(()),
            |_| panic!("dry-run must never reach save"),
        )
        .unwrap();
    }

    #[test]
    fn cancellation_after_a_commit_leaves_only_that_chunk() {
        let data = fixture(&vec![memory("row"); CHUNK_ROWS + 1]);
        let mut saved = 0;
        let cancel = Cancel::new();
        let error = import_rows(
            &mut Cursor::new(data),
            &mappings(),
            &cancel,
            false,
            &str::to_owned,
            |_| Ok(()),
            |chunk| {
                saved += chunk.len();
                cancel.cancel();
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "CANCELLED");
        assert_eq!(saved, CHUNK_ROWS);
    }

    #[test]
    fn in_place_edit_after_validation_is_rejected_before_saving_the_changed_chunk() {
        let mut rows = vec![memory("before"); CHUNK_ROWS * 2];
        let data = fixture(&rows);
        rows.last_mut().unwrap()["body"] = json!("edited");
        let changed = fixture(&rows);
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), data).unwrap();
        let mut saved = 0;
        let error = import_rows(
            &mut BufReader::new(File::open(file.path()).unwrap()),
            &mappings(),
            &Cancel::new(),
            false,
            &str::to_owned,
            |_| Ok(()),
            |chunk| {
                saved += chunk.len();
                fs::write(file.path(), &changed).unwrap();
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.reason, Some("JSONL_FOOTER_MISMATCH"));
        assert_eq!(saved, CHUNK_ROWS);
    }

    #[test]
    fn duplicate_and_conflict_counts_span_transactions() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let dispatcher = CoreDispatcher::new(&paths, Storage::open(&paths));
        let scope = dispatcher
            .core()
            .unwrap()
            .create_scope("target", &[], &[], &dispatcher.cancel)
            .unwrap();
        let mappings = Map::from_iter([(SCOPE.to_owned(), json!(scope.to_string()))]);
        let mut rows = vec![memory("same"); CHUNK_ROWS + 2];
        rows.last_mut().unwrap()["body"] = json!("different");
        let mut counts = Counts::default();
        import_rows(
            &mut Cursor::new(fixture(&rows)),
            &mappings,
            &dispatcher.cancel,
            false,
            &str::to_owned,
            |envs| register_missing(dispatcher.core()?, envs, &dispatcher.cancel),
            |chunk| {
                save_chunk(dispatcher.core()?, &dispatcher.cancel, chunk, &mut counts).map(|_| ())
            },
        )
        .unwrap();
        assert_eq!(
            counts.value(),
            json!({"saved":1,"duplicates":CHUNK_ROWS,"conflicts":1,"invalid":0})
        );
    }

    #[test]
    fn rows_whose_original_memory_is_in_the_target_scope_are_duplicates() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let dispatcher = CoreDispatcher::new(&paths, Storage::open(&paths));
        let core = dispatcher.core().unwrap();
        let scope = dispatcher
            .core()
            .unwrap()
            .create_scope("target", &[], &[], &dispatcher.cancel)
            .unwrap();
        let original = core
            .save(
                &SaveInput {
                    environment_id: dispatcher.environment_id().unwrap(),
                    time_zone: None,
                    scope_id: scope,
                    body: "kept".into(),
                    source_tag: None,
                    speaker: None,
                    occurred_at: None,
                    conversation_id: None,
                    dedupe_key: Some(b"memnive-remember:original".to_vec()),
                },
                &dispatcher.cancel,
            )
            .unwrap();
        let mut kept = memory("kept");
        kept["attributes"]["inputId"] = json!(original.to_string());
        let rows = [kept, memory("new")];
        let mappings = Map::from_iter([(SCOPE.to_owned(), json!(scope.to_string()))]);
        let mut counts = Counts::default();
        for (rows, should_save) in [(&rows[..1], false), (&rows[..], true)] {
            import_rows(
                &mut Cursor::new(fixture(rows)),
                &mappings,
                &dispatcher.cancel,
                false,
                &str::to_owned,
                |envs| register_missing(dispatcher.core()?, envs, &dispatcher.cancel),
                |chunk| {
                    assert_eq!(
                        save_chunk(core, &dispatcher.cancel, chunk, &mut counts)?,
                        should_save
                    );
                    Ok(())
                },
            )
            .unwrap();
        }
        assert_eq!(
            counts.value(),
            json!({"saved":1,"duplicates":2,"conflicts":0,"invalid":0})
        );
    }

    #[test]
    fn relative_transfer_paths_report_the_field_before_file_access() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let dispatcher = CoreDispatcher::new(&paths, Storage::RestorePending);
        let (connection, _) = dispatcher
            .connect(&json!({"connectionKind":"global-admin"}), None)
            .unwrap();
        for (method, field) in [
            ("admin.data.export", "destination"),
            ("admin.data.import", "source"),
        ] {
            let error = dispatcher
                .data(
                    method,
                    &json!({"scopeId":SCOPE,field:"nested/data.jsonl"}),
                    &connection,
                )
                .unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT");
        }
    }
}
