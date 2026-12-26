//! Lane zero offers a slot to extraction, then takes one persona step.
//! Only the dispatcher opens a persona. No Core job spans a round trip.
use super::{Admission, Config, CoreJobs, Generator, Lane, Provider, Stage, Work};
use crate::worker::{Command, WorkerClient, dispatcher::CoreDispatcher};
use memnive_core::{ApiError, ApiErrorKind, Cancel, LlmRequest};
use psynive_core::{
    CallRequest, ConsolidationAttempt, ConsolidationLease, ReflectionAttempt, ReflectionGenerator,
    ReflectionLease, ReflectionReply, ReflectionRequest,
};
use std::{
    cell::Cell,
    num::NonZeroU32,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(in crate::worker) enum Lease {
    Reflection(ReflectionLease),
    Consolidation(ConsolidationLease),
}

pub(in crate::worker) enum Outcome {
    Reflection {
        attempt: Box<ReflectionAttempt>,
        api_called: bool,
    },
    Consolidation {
        attempt: Box<ConsolidationAttempt>,
        api_called: bool,
    },
}

impl Outcome {
    pub(in crate::worker) fn has_api_call(&self) -> bool {
        match self {
            Self::Reflection { api_called, .. } | Self::Consolidation { api_called, .. } => {
                *api_called
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::worker) struct Grant {
    pub(in crate::worker) id: String,
    pub(in crate::worker) generation: uuid::Uuid,
}

pub(in crate::worker) enum Request {
    Acquire {
        revision: i64,
        limit: Option<u32>,
        reply: mpsc::Sender<Option<(Grant, Lease)>>,
    },
    Commit(Grant, Outcome),
}

impl Request {
    pub(in crate::worker) fn execute(self, dispatcher: &mut CoreDispatcher<'_>, cancel: &Cancel) {
        match self {
            Self::Acquire {
                revision,
                limit,
                reply,
            } => {
                if cancel.is_cancelled() {
                    return;
                }
                let acquired = dispatcher.acquire_learning(revision, limit, cancel);
                if let Err(mpsc::SendError(Some((grant, lease)))) = reply.send(acquired) {
                    dispatcher.abort_learning(&grant, lease);
                }
            }
            // A pause cancels admission. Only closing the database invalidates the grant.
            Self::Commit(grant, output) => dispatcher.commit_learning(&grant, output),
        }
    }
}

impl Lease {
    pub(in crate::worker) fn abort(self) -> Outcome {
        // A pre-cancelled attempt releases the reservation without sending a call.
        let cancel = Cancel::new();
        cancel.cancel();
        self.generate(&Aborted, &cancel)
    }

    pub(in crate::worker) fn generate(
        self,
        generator: &dyn ReflectionGenerator,
        cancel: &Cancel,
    ) -> Outcome {
        let tracking = TrackingGenerator {
            generator,
            api_called: Cell::new(false),
        };
        match self {
            Self::Reflection(lease) => Outcome::Reflection {
                attempt: Box::new(lease.generate(&tracking, NonZeroU32::new(2).unwrap(), cancel)),
                api_called: tracking.api_called.get(),
            },
            Self::Consolidation(lease) => Outcome::Consolidation {
                attempt: Box::new(lease.generate(&tracking, cancel)),
                api_called: tracking.api_called.get(),
            },
        }
    }
}

struct TrackingGenerator<'a> {
    generator: &'a dyn ReflectionGenerator,
    api_called: Cell<bool>,
}

impl ReflectionGenerator for TrackingGenerator<'_> {
    fn provider_id(&self) -> &str {
        self.generator.provider_id()
    }

    fn model_id(&self) -> &str {
        self.generator.model_id()
    }

    fn input_limit_bytes(&self) -> u32 {
        self.generator.input_limit_bytes()
    }

    fn permit(&self, request: &CallRequest<'_>) -> bool {
        self.generator.permit(request)
    }

    fn generate(
        &self,
        request: &ReflectionRequest,
        cancel: &Cancel,
    ) -> Result<ReflectionReply, ApiError> {
        self.api_called.set(true);
        self.generator.generate(request, cancel)
    }
}

struct Aborted;

impl ReflectionGenerator for Aborted {
    fn model_id(&self) -> &str {
        ""
    }

    fn input_limit_bytes(&self) -> u32 {
        0
    }

    fn permit(&self, _: &CallRequest<'_>) -> bool {
        false
    }

    fn generate(&self, _: &ReflectionRequest, _: &Cancel) -> Result<ReflectionReply, ApiError> {
        Err(ApiErrorKind::Cancelled.into())
    }
}

pub(in crate::worker) struct Scan {
    pub(in crate::worker) revision: i64,
    pub(in crate::worker) has_key: bool,
    pub(in crate::worker) pending: bool,
    pub(in crate::worker) next: Instant,
}

#[derive(Clone, Copy)]
pub(super) struct LearningContext<'a> {
    pub(super) config: &'a Config,
    pub(super) provider: &'a Provider,
    pub(super) generator: Option<&'a dyn Generator>,
}

impl Work {
    pub(super) fn learn(
        &self,
        client: &WorkerClient,
        jobs: &CoreJobs,
        stopped: &AtomicBool,
        context: &LearningContext<'_>,
        delay: &mut Duration,
    ) {
        let LearningContext {
            config,
            provider,
            generator,
        } = *context;
        if !config.persona_learning.values().any(|&enabled| enabled) {
            return;
        }
        if let Some(scan) = &self.lock().learning
            && scan.revision == config.revision
            && scan.has_key == generator.is_some()
            && let Some(wait) = scan.next.checked_duration_since(Instant::now())
        {
            *delay = (*delay).min(wait);
            return;
        }
        let Some(cancel) = jobs.cancel_token() else {
            return;
        };
        let (reply, receive) = mpsc::channel();
        let request = Request::Acquire {
            revision: config.revision,
            limit: generator.map(|g| g.input_limit_bytes(Stage::Contents)),
            reply,
        };
        if client
            .send(Command::Learning(cancel.clone(), request))
            .is_err()
        {
            return;
        }
        // Shutdown may stop processing commands with the sender still queued.
        let (grant, lease) = loop {
            match receive.recv_timeout(Duration::from_millis(20)) {
                Ok(Some(job)) => break job,
                Ok(None) => {
                    if let Some(scan) = &self.lock().learning {
                        *delay = (*delay).min(scan.next.saturating_duration_since(Instant::now()));
                    }
                    return;
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                    if !cancel.is_cancelled() && !stopped.load(Ordering::Acquire) =>
                {
                    continue;
                }
                // The dispatcher may have sent the lease and paused jobs
                // between recv_timeout returning and our cancellation check.
                Err(mpsc::RecvTimeoutError::Timeout) => match receive.try_recv() {
                    Ok(Some((grant, lease))) if stopped.load(Ordering::Acquire) => {
                        let _ = client.sender.send(Command::Learning(
                            cancel,
                            Request::Commit(grant, lease.abort()),
                        ));
                        return;
                    }
                    Ok(Some(job)) => break job,
                    _ => return,
                },
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        };
        let adapter = Adapter {
            work: self,
            provider,
            grant: &grant,
            generator: generator.expect("lease requires a generator"),
            cancel: &cancel,
            admission: Cell::new(None),
            result: Cell::new(None),
        };
        let output = lease.generate(&adapter, &cancel);
        // A successful short check supersedes the original HTTP refusal. A
        // failed check (including authentication) is itself a Provider failure.
        if !cancel.is_cancelled()
            && let (Some(admitted), Some(result)) = (adapter.admission.get(), adapter.result.get())
        {
            match result {
                Ok(()) => self.success(provider, Some(admitted.at)),
                Err(ApiErrorKind::Cancelled) => {}
                Err(error) => {
                    self.retry_provider(
                        provider,
                        admitted.revision,
                        error,
                        Some((None, admitted.at)),
                    );
                }
            }
        }
        // Completion of already admitted work must reach shutdown even after
        // the client has closed admission to new requests.
        let _ = client
            .sender
            .send(Command::Learning(cancel, Request::Commit(grant, output)));
    }
}

struct Adapter<'a> {
    work: &'a Work,
    provider: &'a Provider,
    grant: &'a Grant,
    generator: &'a dyn Generator,
    cancel: &'a Cancel,
    admission: Cell<Option<Admission>>,
    result: Cell<Option<Result<(), ApiErrorKind>>>,
}

impl ReflectionGenerator for Adapter<'_> {
    fn provider_id(&self) -> &str {
        self.generator.provider_id()
    }

    fn model_id(&self) -> &str {
        self.generator.model_id()
    }

    fn input_limit_bytes(&self) -> u32 {
        self.generator.input_limit_bytes(Stage::Contents)
    }

    fn permit(&self, _: &CallRequest<'_>) -> bool {
        let local = self.work.local_personas();
        let admitted = self.work.admit_if(
            self.provider,
            self.cancel,
            Lane::Generation(0),
            |state, config| {
                state.learning_grant.as_ref() == Some(self.grant)
                    && config.learns(&self.grant.id)
                    && local
                    && crate::capture::Store::local(&self.work.paths)
                        .and_then(|store| store.permits_learning(&self.grant.id))
                        .unwrap_or(false)
            },
        );
        self.admission.set(admitted);
        admitted.is_some()
    }

    fn generate(
        &self,
        request: &ReflectionRequest,
        cancel: &Cancel,
    ) -> Result<ReflectionReply, ApiError> {
        let result = self.generator.generate(
            &LlmRequest {
                stage: Stage::Contents,
                input_limit_bytes: self.input_limit_bytes(),
                instructions: request.instructions,
                input: request.input.clone(),
                response_schema: request.response_schema,
            },
            cancel,
        );
        // Match HttpReflectionGenerator before reporting provider health or
        // letting a refused reply reach the persona as a proposal.
        let result = result.and_then(|reply| {
            if reply.text.is_empty() || reply.stop_reason.as_deref() == Some("refusal") {
                return Err(ApiError {
                    kind: ApiErrorKind::InvalidResponse,
                    usage: reply.usage,
                });
            }
            Ok(ReflectionReply {
                text: reply.text,
                usage: reply.usage,
                stop_reason: reply.stop_reason,
            })
        });
        self.result.set(Some(
            result.as_ref().map(|_| ()).map_err(|error| error.kind),
        ));
        result
    }
}
