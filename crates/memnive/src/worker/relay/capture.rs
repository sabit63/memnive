//! One queue consumer per terminal. No network wait holds queue.lock or the
//! dispatcher. Only this thread publishes remote work permissions.
use super::{Client, HANDSHAKE, REQUEST, client, compatible, invalid, negotiate, read, send};
use crate::{
    capture::{
        DELIVERY_RETENTION_MS, Destination, Entry, Policy, PolicyScope, Scope, Store,
        remote_persona::{Delivery, Query, Target},
    },
    history::chunks::Chunk,
    platform::{PlatformPaths, capture_since},
    worker::dispatcher::capture_queue::{codex_settings, destination},
};
use memnive_protocol::{
    frame::MAX_JSON_PAYLOAD_BYTES,
    relay::{Admission, CaptureReply as Reply, CaptureRequest as Request, Handshake},
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::{runtime::Runtime, sync::oneshot, time::timeout};

const POLL: Duration = Duration::from_millis(200);
const REFRESH: Duration = Duration::from_secs(30);

pub(super) type Refresh = Option<oneshot::Sender<()>>;

pub(in crate::worker) struct Capture {
    thread: Option<thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    waiting: Arc<AtomicBool>,
}

impl Capture {
    pub(in crate::worker) fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Relaxed)
            && self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(in crate::worker) fn start_capture(
    paths: &PlatformPaths,
    client: Arc<Client>,
) -> io::Result<Capture> {
    let store = Store::for_home(&paths.home)?;
    let paths = paths.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let stop = Arc::new(AtomicBool::new(false));
    let waiting = Arc::new(AtomicBool::new(true));
    let (tx, rx) = mpsc::channel();
    let _ = client.refresh.set(tx);
    let mut queue = Queue {
        client,
        runtime,
        stop: stop.clone(),
        zone_warning: false,
        stream: None,
        store: Arc::new(store),
        paths,
    };
    let hold = waiting.clone();
    let thread = thread::Builder::new()
        .name("memnive-relay-capture".into())
        .spawn(move || {
            let _ = queue.store.cleanup_on_startup();
            let cleanup_local = |paths: &PlatformPaths, now| {
                let _ = Store::local(paths).and_then(|store| store.cleanup_old_turns(now));
            };
            cleanup_local(&queue.paths, chrono::Utc::now().timestamp_millis());
            let mut refresh = Instant::now();
            let mut cleanup = Instant::now();
            let mut after = None;
            let mut after_persona = None;
            let mut delay = POLL;
            let mut warned = None;
            let mut wake: Option<Refresh> = None;
            while !queue.stop.load(Ordering::Relaxed) {
                let now = chrono::Utc::now().timestamp_millis();
                if cleanup.elapsed() >= Duration::from_secs(60) {
                    let _ = super::snapshot::expire(&queue.paths);
                    let _ = queue.store.cleanup_old_turns(now);
                    cleanup_local(&queue.paths, now);
                    cleanup = Instant::now();
                }
                let pending = queue.pending(&mut after, now);
                let forget = queue.forget(now);
                let mut failure = forget
                    .as_ref()
                    .err()
                    .map(|e| ("forget", e.kind()))
                    .or_else(|| pending.as_ref().err().map(|e| ("queue read", e.kind())));
                let mut progress = false;
                if wake.is_some() || Instant::now() >= refresh || matches!(pending, Ok(Some(_))) {
                    let result = queue.refresh();
                    if let Some(Some(done)) = wake.take() {
                        let _ = done.send(());
                    }
                    if let Err(e) = result {
                        failure = Some(("policy refresh", e.kind()));
                        refresh = Instant::now();
                    } else {
                        refresh = Instant::now() + REFRESH;
                        if let Ok(Some(entry)) = pending {
                            match queue.deliver(&entry) {
                                Ok(()) => progress = true,
                                // The Hook still has time to confirm its context.
                                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                                Err(e) => failure = Some(("delivery", e.kind())),
                            }
                        }
                    }
                }
                let mut staged = None;
                match queue.deliver_persona(&mut after_persona, &mut staged) {
                    Ok(sent) => progress |= sent,
                    Err(e) => failure = Some(("persona delivery", e.kind())),
                }
                if let Some((stage, kind)) = failure {
                    if failure != warned
                        && !queue.stop.load(Ordering::Relaxed)
                        && crate::worker_logs::append(
                            &queue.paths.root.join("logs"),
                            "warning",
                            "CAPTURE_DELIVERY_FAILED",
                            &format!(
                                "Automatic capture {stage} failed ({kind}) and will be retried."
                            ),
                            None,
                        )
                        .is_ok()
                    {
                        warned = failure;
                    }
                } else {
                    warned = None;
                }
                // Keep draining either queue when only the other one fails.
                hold.store(
                    matches!(forget, Ok(true)) || progress || staged.is_some(),
                    Ordering::Relaxed,
                );
                delay = if failure.is_some() && !progress {
                    (delay.max(POLL) * 2).min(REFRESH)
                } else if progress && failure.is_none() {
                    Duration::ZERO
                } else {
                    POLL
                };
                // Keep the normal poll for seals and cancellations, but never
                // let transport backoff sleep past a staged reply.
                let wait = staged.map_or(delay, |at| {
                    delay.min(crate::capture::persona::staged_delay(
                        at,
                        chrono::Utc::now().timestamp_millis(),
                    ))
                });
                let until = Instant::now() + wait;
                loop {
                    if queue.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    wake = rx
                        .recv_timeout(until.saturating_duration_since(Instant::now()).min(POLL))
                        .ok();
                    if wake.is_some() || Instant::now() >= until {
                        break;
                    }
                }
            }
        })?;
    Ok(Capture {
        thread: Some(thread),
        stop,
        waiting,
    })
}

struct Queue {
    client: Arc<Client>,
    runtime: Runtime,
    stop: Arc<AtomicBool>,
    zone_warning: bool,
    stream: Option<Box<dyn super::Stream>>,
    store: Arc<Store>,
    paths: PlatformPaths,
}

impl Queue {
    fn pending(&self, after: &mut Option<String>, now: i64) -> io::Result<Option<Entry>> {
        if !self.store.has_pending()? {
            return Ok(None);
        }
        let Some(next) = self.store.next_with_pending(after.as_deref(), |_| {})? else {
            return Ok(None);
        };
        *after = Some(next.conversation);
        let Some(entry) = next.entry? else {
            return Ok(None);
        };
        let prepared = &entry.prepared;
        let reason = if self.store.marked(prepared)? {
            Some("CAPTURE_FORGOTTEN")
        } else if let Destination::Bound(scope) = &entry.scope {
            let receipt = self.store.turn_receipt(prepared)?;
            prepared
                .body
                .chunks
                .iter()
                .any(|c| {
                    receipt
                        .deliveries
                        .get(&delivery_id(scope, c))
                        .is_some_and(|at| now.saturating_sub(*at) >= DELIVERY_RETENTION_MS)
                })
                .then_some("CAPTURE_DELIVERY_EXPIRED")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.store.finish(&entry, "stopped", Some(reason))?;
            return Ok(None);
        }
        Ok(Some(entry))
    }

    fn call(&mut self, request: Request) -> io::Result<Reply> {
        self.exchange(|| Ok(Some((request, None))))?
            .ok_or_else(invalid)
    }

    fn deliver_persona(
        &mut self,
        after: &mut Option<String>,
        staged: &mut Option<i64>,
    ) -> io::Result<bool> {
        let (key, deadline) = self.store.next_remote_delivery(after.as_deref())?;
        *staged = deadline;
        let Some(key) = key else {
            return Ok(false);
        };
        *after = Some(key.clone());
        let store = self.store.clone();
        let registration = self.client.upstream.registration_id.clone();
        let mut cancel = false;
        let response = self.exchange(|| {
            let Some(delivery) = store.start_remote_delivery(&key, &registration)? else {
                return Ok(None);
            };
            Ok(Some(match delivery {
                Delivery::Cancel => {
                    cancel = true;
                    (Request::PersonaCancel { turn: key.clone() }, None)
                }
                Delivery::Pair {
                    ticket,
                    prompt,
                    answer,
                    ..
                } => (
                    Request::PersonaPrompt {
                        turn: key.clone(),
                        ticket: ticket.to_string(),
                        text: prompt.text,
                        occurred_at: prompt.occurred_at,
                    },
                    Some(Request::PersonaReply {
                        turn: key.clone(),
                        text: answer.text,
                        occurred_at: answer.occurred_at,
                    }),
                ),
            }))
        })?;
        match response {
            None => return Ok(false),
            Some(Reply::Forgotten) => (),
            Some(Reply::PersonaStored | Reply::TargetGone | Reply::Invalid) if !cancel => (),
            _ => return Err(invalid()),
        }
        store.acknowledge_remote(&key, cancel)?;
        *after = None;
        Ok(true)
    }

    fn exchange(
        &mut self,
        prepare: impl FnOnce() -> io::Result<Option<(Request, Option<Request>)>>,
    ) -> io::Result<Option<Reply>> {
        let mut stream = self.stream.take();
        let client = &self.client;
        let result = self.runtime.block_on(async {
            tokio::select! {
                result = async {
                    if stream.is_none() {
                        stream = Some(timeout(HANDSHAKE,connect(client)).await??);
                    }
                    let stream = stream.as_mut().expect("authenticated");
                    let Some((request,answer))=prepare()? else {return Ok(None)};
                    timeout(REQUEST,async {
                        send(stream,&request).await?;
                        if let Some(answer)=answer {send(stream,&answer).await?;}
                        read(stream,MAX_JSON_PAYLOAD_BYTES).await.map(Some)
                    }).await?
                } => result,
                () = async {
                    while !self.stop.load(Ordering::Relaxed) { tokio::time::sleep(Duration::from_millis(25)).await; }
                } => Err(io::ErrorKind::Interrupted.into()),
            }
        });
        if result.is_ok() {
            self.stream = stream;
        }
        result
    }

    fn refresh(&mut self) -> io::Result<()> {
        let policy = decode_policy(self.call(Request::Policy)?)?;
        let previous = self.store.policy().ok();
        if previous.as_ref() == Some(&policy) {
            return Ok(());
        }
        policy.record_starts(&self.paths, previous.as_ref())?;
        self.store
            .stage_policy(&self.client.upstream.registration_id, &policy)
    }

    fn forget(&mut self, now: i64) -> io::Result<bool> {
        let store = Arc::clone(&self.store);
        store.expire_deliveries(now, |inputs, deliveries| {
            let request = Request::Forget {
                deliveries: deliveries.keys().cloned().collect(),
                inputs: inputs
                    .iter()
                    .map(|(id, scope)| (id.to_string(), scope.to_string()))
                    .collect(),
            };
            match self.call(request)? {
                Reply::Forgotten => Ok(()),
                _ => Err(invalid()),
            }
        })
    }

    fn deliver(&mut self, entry: &Entry) -> io::Result<()> {
        let prepared = &entry.prepared;
        let cancel = memnive_core::Cancel::new();
        let stop = |reason| self.store.finish(entry, "stopped", Some(reason));
        let Some(candidate) = destination(&self.paths, stop, &cancel, entry, |path| {
            let env = crate::process_environment::read().map_err(io::Error::other)?;
            self.runtime.block_on(codex_settings(path, &env, &cancel))
        })?
        else {
            return Ok(());
        };
        let scope = candidate.scope;
        if !self
            .store
            .policy()?
            .scopes
            .iter()
            .any(|p| p.allow_capture && &p.scope == scope)
        {
            return self
                .store
                .finish(entry, "stopped", Some("CAPTURE_PERMISSION_REVOKED"));
        }
        candidate.bind(&self.store, entry)?;
        // A missing zone is retryable. Do not start the delivery retention
        // clock until we can actually send a save.
        let zone = self.client.time_zone().map_err(|message| {
            if !self.zone_warning {
                self.zone_warning = crate::worker_logs::append(
                    &self.paths.root.join("logs"),
                    "warning",
                    "CAPTURE_UNAVAILABLE",
                    message,
                    None,
                )
                .is_ok();
            }
            io::Error::other(message)
        })?;
        self.zone_warning = false;
        for chunk in &prepared.body.chunks {
            let delivery = delivery_id(scope, chunk);
            let now = chrono::Utc::now().timestamp_millis();
            let Some(mut turn) = self.store.begin_delivery(prepared, &delivery, now)? else {
                return self
                    .store
                    .finish(entry, "stopped", Some("CAPTURE_FORGOTTEN"));
            };
            if now.saturating_sub(turn.deliveries[&delivery]) >= DELIVERY_RETENTION_MS {
                return self
                    .store
                    .finish(entry, "stopped", Some("CAPTURE_DELIVERY_EXPIRED"));
            }
            let reply = self.call(Request::Save {
                persona_turn: turn.persona_bound.then(|| prepared.turn.clone()),
                delivery,
                scope: scope.id.to_string(),
                epoch: scope.epoch.clone(),
                identity: prepared.identity.clone(),
                event: chunk.event.clone(),
                index: chunk.index,
                speaker: chunk.speaker.clone(),
                content: chunk.content.clone(),
                source: entry.source.clone(),
                occurred_at: entry.created_at,
                time_zone: zone.clone(),
            })?;
            let reason = match reply {
                Reply::Stored { id } => {
                    turn.inputs
                        .insert(id.parse().map_err(|_| invalid())?, scope.id);
                    self.store.write_turn_receipt(prepared, &turn)?;
                    continue;
                }
                Reply::Forgotten => "CAPTURE_FORGOTTEN",
                Reply::Revoked => "CAPTURE_PERMISSION_REVOKED",
                Reply::Invalid => "CAPTURE_INVALID_RECORD",
                _ => return Err(invalid()),
            };
            return self.store.finish(entry, "stopped", Some(reason));
        }
        self.store.finish(entry, "stored", None)
    }
}

pub(super) fn delivery_id(scope: &Scope, chunk: &Chunk) -> String {
    // The ledger partitions by registration. Within it, match Core's logical
    // event even when the same Hook was admitted twice.
    crate::encoding::sha256_hex(format!(
        "{}:{}:{}:{}",
        scope.id, chunk.session, chunk.event, chunk.index
    ))
}

fn decode_policy(reply: Reply) -> io::Result<Policy> {
    let Reply::Policy {
        scopes,
        persona_generation,
    } = reply
    else {
        return Err(invalid());
    };
    Ok(Policy {
        persona_generation: persona_generation
            .map(|id| id.parse().map_err(|_| invalid()))
            .transpose()?,
        scopes: scopes
            .into_iter()
            .map(|s| {
                Ok(PolicyScope {
                    allow_capture: s.allow_capture,
                    scope: Scope {
                        id: s.id.parse().map_err(|_| invalid())?,
                        name: s.name,
                        epoch: s.epoch,
                    },
                })
            })
            .collect::<io::Result<_>>()?,
    })
}

impl Policy {
    pub(crate) fn record_starts(
        &self,
        paths: &PlatformPaths,
        previous: Option<&Policy>,
    ) -> io::Result<()> {
        self.record_starts_with_undo(paths, previous, None)
    }

    pub(crate) fn record_starts_with_undo(
        &self,
        paths: &PlatformPaths,
        previous: Option<&Policy>,
        replacement: Option<&std::path::Path>,
    ) -> io::Result<()> {
        let enabled = |name: &str| {
            self.scopes.iter().any(|s| {
                s.allow_capture
                    && s.scope.name == name
                    && !previous.is_some_and(|old| old.scopes.contains(s))
            })
        };
        if self.scopes.iter().any(|s| enabled(&s.scope.name)) {
            let catalog =
                crate::integration::catalog::read(&paths.root.join("integrations.v1.json"))
                    .map_err(|e| io::Error::other(e.message))?;
            capture_since::record_matching_with_undo(
                &paths.home,
                &capture_since::capture_agents(&catalog),
                chrono::Utc::now(),
                enabled,
                replacement,
            )?;
        }

        Ok(())
    }
}

pub(super) async fn initial_policy(
    upstream: &super::config::Upstream,
    environment: &super::Environment,
) -> io::Result<(Policy, uuid::Uuid)> {
    let mut stream = client::dial(&upstream.host, upstream.port).await?;
    let database_id =
        timeout(HANDSHAKE, authenticate(&mut stream, upstream, environment)).await??;
    timeout(REQUEST, async {
        send(&mut stream, &Request::Policy).await?;
        decode_policy(read(&mut stream, MAX_JSON_PAYLOAD_BYTES).await?)
            .map(|policy| (policy, database_id))
    })
    .await?
}

// Each Client belongs to one immutable upstream registration. Explicit
// generations share its context lock, never the default policy on disk.
#[derive(Default)]
pub(super) struct ContextChannel {
    pub(super) stream: Option<Box<dyn super::Stream>>,
    generations: std::collections::HashMap<String, uuid::Uuid>,
}

impl Client {
    pub(in crate::worker) async fn persona_context(
        &self,
        query: Query,
    ) -> crate::error::DispatchResult<Option<(String, uuid::Uuid)>> {
        use crate::error::DispatchError;
        let deadline = query
            .deadline
            .min(Instant::now() + crate::hook::PERSONA_CONTEXT_TIMEOUT);
        let reply = tokio::time::timeout_at(deadline.into(), self.query_context(query, deadline))
            .await
            .map_err(DispatchError::internal_with_cause)?
            .map_err(DispatchError::internal_with_cause)?;
        match reply {
            Reply::PersonaContext { context, ticket } => Ok(Some((
                context,
                ticket.parse().map_err(DispatchError::internal_with_cause)?,
            ))),
            Reply::PersonaNotFound => {
                Err(DispatchError::new("NOT_FOUND", -32002, "Persona not found"))
            }
            _ => Ok(None),
        }
    }

    // Leave the stream slot empty on cancellation, partial frames or timeout.
    async fn query_context(&self, query: Query, deadline: Instant) -> io::Result<Reply> {
        let mut channel = self.context.lock().await;
        let registration = self.upstream.registration_id.clone();
        let Query {
            store,
            directory,
            selection,
            key,
            identity,
            text,
            ..
        } = query;
        let (store, target) = tokio::task::spawn_blocking(move || {
            let target = store.remote_target(&registration, &directory, &selection);
            (store, target)
        })
        .await?;
        let Some(target) = target? else {
            return Ok(Reply::NoContext);
        };
        if channel.stream.as_mut().is_some_and(|s| s.disconnected()) {
            channel.stream = None;
        }
        let mut stream = match channel.stream.take() {
            Some(stream) => stream,
            None => connect(self).await?,
        };
        let (persona_id, generation) = match target {
            Target::Default(generation) => (None, generation),
            Target::Explicit(id) if let Some(&generation) = channel.generations.get(&id) => {
                (Some(id), generation)
            }
            Target::Explicit(id) => {
                let request = Request::PersonaGeneration {
                    persona_id: id.clone(),
                };
                send(&mut stream, &request).await?;
                match read(&mut stream, 4096).await? {
                    Reply::PersonaGeneration { generation } => {
                        let generation = generation.parse().map_err(|_| invalid())?;
                        channel.generations.insert(id.clone(), generation);
                        (Some(id), generation)
                    }
                    reply @ (Reply::PersonaNotFound | Reply::NoContext) => {
                        channel.stream = Some(stream);
                        return Ok(reply);
                    }
                    _ => return Err(invalid()),
                }
            }
        };
        let budget_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if budget_ms == 0 {
            return Ok(Reply::NoContext);
        }
        send(
            &mut stream,
            &Request::PersonaContext {
                turn: key,
                identity,
                persona_id: persona_id.clone(),
                generation: generation.to_string(),
                query: crate::worker::dispatcher::persona_query(&text),
                budget_ms,
            },
        )
        .await?;
        let reply = read(&mut stream, MAX_JSON_PAYLOAD_BYTES).await?;
        match (&reply, persona_id) {
            (Reply::PersonaContext { context, .. }, _) if valid_persona_context(context) => {}
            (Reply::NoContext, _) => {}
            (Reply::PersonaNotFound | Reply::StaleGeneration, Some(id)) => {
                channel.generations.remove(&id);
            }
            (Reply::StaleGeneration, None) => {
                let registration = self.upstream.registration_id.clone();
                let refresh = self.refresh.get().cloned();
                tokio::task::spawn_blocking(move || {
                    let result = store.invalidate_generation(&registration, generation);
                    if let Some(refresh) = refresh {
                        let _ = refresh.send(None);
                    }
                    result
                })
                .await??;
            }
            _ => return Err(invalid()),
        }
        if Instant::now() >= deadline {
            return Ok(Reply::NoContext);
        }
        channel.stream = Some(stream);
        Ok(reply)
    }
}

fn valid_persona_context(context: &str) -> bool {
    !context.trim().is_empty()
        && context
            .encode_utf16()
            .nth(crate::hook::persona_context_limit())
            .is_none()
}

async fn connect(client: &Client) -> io::Result<Box<dyn super::Stream>> {
    let upstream = &client.upstream;
    #[cfg(test)]
    let injected = client.capture_stream.lock().unwrap().take();
    #[cfg(not(test))]
    let injected: Option<Box<dyn super::Stream>> = None;
    let mut stream = match injected {
        Some(stream) => stream,
        None => client.connect().await?,
    };
    authenticate(stream.as_mut(), upstream, &client.environment).await?;
    Ok(stream)
}

async fn authenticate(
    stream: &mut (impl super::Stream + ?Sized),
    upstream: &super::config::Upstream,
    environment: &super::Environment,
) -> io::Result<uuid::Uuid> {
    if !compatible(&negotiate(stream).await?) {
        return Err(io::Error::new(io::ErrorKind::Unsupported, invalid()));
    }
    send(
        stream,
        &Handshake::Worker {
            registration_id: upstream.registration_id.clone(),
            token: upstream.token.clone(),
            environment: environment.clone(),
        },
    )
    .await?;
    let Admission::Accepted { database_id } = read(stream, 4096).await? else {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, invalid()));
    };
    database_id.parse().map_err(|_| invalid())
}
