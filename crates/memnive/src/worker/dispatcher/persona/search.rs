//! Core owns the query cache. Probe it during normal lexical rendering, and
//! resume a miss by reopening the persona and rendering against current data.
use super::{Connection, CoreDispatcher, DispatchResult, Value, context};
use crate::worker::{
    dispatcher::{conflict, denied},
    relay,
    storage::Storage,
    work::QueryEmbedding,
};
use memnive_core::{ApiError, ApiErrorKind, Cancel, Embedder, VectorTarget};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

type Vectors = Result<Vec<Vec<f32>>, ApiError>;

pub(in crate::worker) struct Operation {
    pub(in crate::worker::dispatcher) method: String,
    pub(in crate::worker::dispatcher) input: Value,
    pub(in crate::worker::dispatcher) connection: String,
    pub(in crate::worker::dispatcher) context: relay::Context,
}

pub(in crate::worker) struct Remote {
    pub(in crate::worker::dispatcher) key: String,
    pub(in crate::worker::dispatcher) session: String,
    pub(in crate::worker::dispatcher) persona_id: Option<String>,
    pub(in crate::worker::dispatcher) generation: uuid::Uuid,
    pub(in crate::worker::dispatcher) query: String,
}

pub(in crate::worker) struct Job {
    pub(super) query: QueryEmbedding,
    pub(super) persona: String,
    pub(super) texts: Vec<String>,
    pub(super) texts_per_call: usize,
    pub(super) generation: [u8; 16],
    pub(super) deletions: u64,
    pub(super) cache_epoch: u64,
    pub(super) revision: i64,
    pub(super) deadline: Instant,
}

pub(in crate::worker) struct Search {
    pub(in crate::worker::dispatcher) deadline: Instant,
    pub(super) phase: Phase,
    pub(super) simulation: bool,
    pub(super) provider_timed_out: bool,
}

pub(super) enum Phase {
    Initial,
    Pending(Box<Job>),
    // None marks only the query whose local provider deadline expired.
    Complete(Box<Job>, HashMap<String, Option<Vectors>>),
}

impl Search {
    pub(in crate::worker::dispatcher) fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            phase: Phase::Initial,
            simulation: false,
            provider_timed_out: false,
        }
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self.phase, Phase::Pending(_))
    }

    pub(in crate::worker::dispatcher) fn into_job(self) -> Option<Box<Job>> {
        match self.phase {
            Phase::Pending(job) => Some(job),
            _ => None,
        }
    }

    pub(super) fn budget(&self) -> Duration {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        // On resume the provider can no longer block. Allow lexical rendering
        // to use the fallback reserve even if the provider used its full budget.
        if matches!(self.phase, Phase::Complete(..)) {
            // Keep room for ticket publication and the reply.
            remaining.saturating_sub(Duration::from_millis(50))
        } else {
            remaining.saturating_sub(margin()).min(context::SEARCH_TIME)
        }
    }

    pub(super) fn inspection_budget(&self) -> Duration {
        if self.simulation {
            return context::SEARCH_TIME
                .min(self.deadline.saturating_duration_since(Instant::now()));
        }
        // Explicit inspection has no hook reply deadline. Its provider is still bounded.
        if matches!(self.phase, Phase::Complete(..)) {
            context::SEARCH_TIME
        } else {
            self.budget()
        }
    }

    pub(super) fn timed_out(&self) -> bool {
        self.provider_timed_out
    }

    pub(in crate::worker) fn current(&self, dispatcher: &CoreDispatcher<'_>) -> bool {
        matches!((&self.phase, &dispatcher.storage),
            (Phase::Complete(job, _), Storage::Available { generation, .. }) if *generation == job.generation)
    }
}

fn margin() -> Duration {
    crate::host::PERSONA_CONTEXT_TIMEOUT.saturating_sub(context::SEARCH_TIME)
}

// Queueing and provider work share one deadline. The blocking call owns its
// permit even if the requester stops waiting before the provider returns.
async fn embed(
    slots: Arc<Semaphore>,
    until: Instant,
    cancel: &Cancel,
    call: impl FnOnce(&Cancel) -> Vectors + Send + 'static,
) -> Option<Vectors> {
    let flag = Cancel::new();
    let token = flag.clone();
    let request = cancel.clone();
    let run = async move {
        let Ok(permit) = slots.acquire_owned().await else {
            return Some(Err(ApiErrorKind::Cancelled.into()));
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if request.is_cancelled() || token.is_cancelled() {
                return Some(Err(ApiErrorKind::Cancelled.into()));
            }
            (Instant::now() < until).then(|| call(&token))
        })
        .await
        .unwrap_or_else(|_| Some(Err(ApiErrorKind::InvalidResponse.into())))
    };
    // Only our own deadline yields None. Provider timeouts still update health.
    let result = tokio::select! {
        biased;
        () = crate::worker::runtime::cancelled(cancel) => Some(Err(ApiErrorKind::Cancelled.into())),
        result = run => result,
        () = tokio::time::sleep_until(until.into()) => None,
    };
    flag.cancel();
    result
}

const RENDER_RESERVE: Duration = Duration::from_secs(1);

impl Job {
    async fn embed_chunk(
        &self,
        texts: &[String],
        deadline: Instant,
        cancel: &Cancel,
        slots: &Arc<Semaphore>,
    ) -> Option<Vectors> {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let until = deadline.min(now + context::SEARCH_TIME);
        let embedder = Arc::clone(&self.query.embedder);
        let inputs = texts.to_vec();
        embed(Arc::clone(slots), until, cancel, move |token| {
            let batch = inputs.iter().map(String::as_str).collect::<Vec<_>>();
            let vectors = embedder.embed(&batch, token)?;
            if vectors.len() != batch.len() {
                return Err(ApiErrorKind::InvalidResponse.into());
            }
            Ok(vectors)
        })
        .await
    }

    pub(in crate::worker) async fn run(
        self: Box<Self>,
        cancel: &Cancel,
        slots: Arc<Semaphore>,
    ) -> Search {
        let mut results = HashMap::new();
        // Preserve the shorter Hook deadline and leave a full render budget on replay.
        let now = Instant::now();
        let reserve =
            if self.deadline.saturating_duration_since(now) > context::SEARCH_TIME + margin() {
                RENDER_RESERVE
            } else {
                margin()
            };
        let deadline = self.deadline.checked_sub(reserve).unwrap_or(now);
        for chunk in self.texts.chunks(self.texts_per_call.max(1)) {
            if cancel.is_cancelled() {
                break;
            }
            match self.embed_chunk(chunk, deadline, cancel, &slots).await {
                Some(Ok(vectors)) => {
                    for (text, vector) in chunk.iter().zip(vectors) {
                        results.insert(text.clone(), Some(Ok(vec![vector])));
                    }
                }
                Some(Err(error))
                    if chunk.len() > 1
                        && error.kind != ApiErrorKind::Cancelled
                        && Instant::now() < deadline =>
                {
                    // Isolate a bad input without retrying successful chunks.
                    for text in chunk {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let result = self
                            .embed_chunk(std::slice::from_ref(text), deadline, cancel, &slots)
                            .await;
                        results.insert(text.clone(), result);
                    }
                }
                failure => {
                    for text in chunk {
                        results.insert(text.clone(), failure.clone());
                    }
                }
            }
        }
        Search {
            deadline: self.deadline,
            simulation: false,
            provider_timed_out: false,
            phase: Phase::Complete(self, results),
        }
    }
}

// Core calls embed only on a cache miss. Capture exactly the text it requested
// and stop the probe before it performs another database search.
pub(super) struct Probe {
    pub(super) target: VectorTarget,
    pub(super) miss: OnceLock<String>,
}

impl Embedder for Probe {
    fn target(&self) -> VectorTarget {
        self.target
    }

    fn embed(&self, texts: &[&str], _: &Cancel) -> Vectors {
        if let [text] = texts {
            let _ = self.miss.set((*text).to_owned());
        }
        Err(ApiErrorKind::Cancelled.into())
    }
}

pub(super) struct Precomputed<'a> {
    pub(super) target: VectorTarget,
    pub(super) query: &'a str,
    pub(super) result: &'a Vectors,
}

impl Embedder for Precomputed<'_> {
    fn target(&self) -> VectorTarget {
        self.target
    }

    fn embed(&self, texts: &[&str], _: &Cancel) -> Vectors {
        if texts != [self.query] {
            return Err(ApiErrorKind::Cancelled.into());
        }
        self.result.clone()
    }
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn search_persona(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
        search: &mut Search,
    ) -> DispatchResult {
        match method {
            "persona.context" => self.persona_context(input, connection, search),
            "persona.http-context" => self.http_context(input, connection, search),
            "admin.persona.inspect" => self.inspect_persona(input, search),
            _ => unreachable!("only persona searches can resume"),
        }
    }

    pub(in crate::worker) fn finish_persona(
        &mut self,
        operation: Operation,
        mut search: Search,
        request_id: &Value,
    ) -> DispatchResult {
        self.cancel.check()?;
        if !search.current(self) {
            return Err(conflict("Storage changed during persona search"));
        }
        self.context = operation.context;
        let connection = self
            .connections
            .get(&operation.connection)
            .ok_or_else(denied)?;
        if connection
            .revoked
            .as_ref()
            .is_some_and(tokio::sync::watch::Receiver::is_closed)
        {
            return Err(denied());
        }
        let value = self
            .search_persona(&operation.method, &operation.input, connection, &mut search)
            .inspect_err(|error| self.log_error(&operation.method, error))?;
        Self::operation_result(&operation.method, &value, request_id)
    }
}

#[tokio::test]
async fn persona_embeddings_bound_provider_calls_and_cancel_waiters() {
    use std::sync::mpsc;
    let client = crate::worker::WorkerClient::new(mpsc::channel().0);
    let slots = client.persona_embeddings;
    let (entered, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let deadline = Instant::now() + Duration::from_secs(5);
    let cancel = Cancel::new();
    let mut jobs = Vec::new();
    for _ in 0..4 {
        let slots = slots.clone();
        let entered = entered.clone();
        let cancel = cancel.clone();
        jobs.push(tokio::spawn(async move {
            embed(slots, deadline, &cancel, move |_| {
                let (release, wait) = mpsc::channel();
                entered.send(release).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(Vec::new())
            })
            .await
        }));
    }
    let mut releases = Vec::new();
    for _ in 0..4 {
        releases.push(
            tokio::time::timeout_at(deadline.into(), calls.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(slots.available_permits(), 0);
    let queued = Cancel::new();
    let wait = embed(slots.clone(), deadline, &queued, |_| {
        panic!("cancelled waiter ran")
    });
    let (result, ()) = tokio::join!(wait, async {
        tokio::task::yield_now().await;
        queued.cancel();
    });
    assert_eq!(result.unwrap().unwrap_err().kind, ApiErrorKind::Cancelled);

    // Cancellation ends the async wait, but these providers ignore their tokens.
    cancel.cancel();
    for job in jobs {
        assert_eq!(
            job.await.unwrap().unwrap().unwrap_err().kind,
            ApiErrorKind::Cancelled
        );
    }
    let until = Instant::now() + Duration::from_millis(30);
    assert!(
        embed(slots.clone(), until, &Cancel::new(), |_| panic!(
            "expired waiter ran"
        ))
        .await
        .is_none()
    );
    assert!(Instant::now() >= until);
    for release in releases {
        release.send(()).unwrap();
    }
    let permits = tokio::time::timeout_at(deadline.into(), slots.acquire_many(4))
        .await
        .unwrap()
        .unwrap();
    drop(permits);
    assert_eq!(slots.available_permits(), 4);
}
