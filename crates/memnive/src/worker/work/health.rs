//! Capture delivery health and per-provider retry windows.
use super::{Admission, State, Work, WorkKey};
use crate::providers::registry::{Provider, Registry};
use chrono::{SecondsFormat, Utc};
use memnive_core::ApiErrorKind;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

const MAX_BACKOFF: Duration = Duration::from_secs(60);

pub(super) fn next_backoff(previous: Duration) -> Duration {
    previous
        .saturating_mul(2)
        .clamp(Duration::from_secs(1), MAX_BACKOFF)
}

#[derive(Default)]
pub(in crate::worker) struct CaptureHealth {
    pub(in crate::worker) unavailable: Option<&'static str>,
    pub(in crate::worker) policy_failed: bool,
    queue_failed: bool,
    failed_conversations: HashSet<String>,
}

impl CaptureHealth {
    pub(in crate::worker) fn record_failure(&mut self, conversation: Option<String>) -> bool {
        match conversation {
            Some(id) => self.failed_conversations.insert(id),
            None => !std::mem::replace(&mut self.queue_failed, true),
        }
    }

    pub(in crate::worker) fn record_success(&mut self, conversation: Option<&str>) {
        self.queue_failed = false;
        if let Some(id) = conversation {
            self.failed_conversations.remove(id);
        }
    }

    pub(in crate::worker) fn retain_pending(&mut self, pending: &HashSet<String>) {
        self.failed_conversations.retain(|id| pending.contains(id));
        if pending.is_empty() {
            self.queue_failed = false;
        }
    }

    pub(in crate::worker) fn check(&self) -> Value {
        if let Some(reason) = self
            .unavailable
            .or(self.policy_failed.then_some("CAPTURE_UNAVAILABLE"))
        {
            json!({"id":"capture","state":"error","reason":reason})
        } else if self.queue_failed || !self.failed_conversations.is_empty() {
            json!({"id":"capture","state":"warning","reason":"CAPTURE_DELIVERY_FAILED"})
        } else {
            json!({"id":"capture","state":"pass"})
        }
    }
}

#[derive(Default)]
pub(super) struct Health {
    last_call: Option<String>,
    pub(super) last_success: Option<String>,
    last_failure: Option<String>,
    failure: Option<&'static str>,
    pub(super) retry: Option<Retry>,
    pub(super) query_retry: Option<Retry>,
    authentication_revision: Option<i64>,
    last_api_error: Option<ApiErrorKind>,
}

pub(super) struct Retry {
    revision: i64,
    pub(super) backoff: Duration,
    started: Instant,
    pub(super) until: Instant,
    next_attempt: String,
    failure: &'static str,
}

impl Retry {
    fn is_pending(&self, revision: i64) -> bool {
        self.revision == revision && self.until > Instant::now()
    }

    /// A call admitted before this wait started was already running when
    /// another thread's call failed. Its outcome tells nothing new about the
    /// Provider, so it neither ends nor lengthens the wait.
    fn began_after(&self, admitted: Option<Instant>) -> bool {
        admitted.is_some_and(|at| at <= self.started)
    }
}

impl Work {
    /// The failure of the Provider's last recorded call, if it failed.
    pub(in crate::worker) fn last_failure(&self, provider: &Provider) -> Option<&'static str> {
        self.lock()
            .health
            .get(provider.id())
            .and_then(|health| health.failure)
    }

    // Compare the entire definition, including credentials, under the same
    // publication guard as the health write. Provider IDs survive edits.
    fn record_current(
        &self,
        provider: &Provider,
        record: impl FnOnce(&mut Health) -> bool,
    ) -> Option<bool> {
        let _snapshot = self.publication.read().expect("configuration snapshot");
        let path = self.paths.root.join("providers.v1.json");
        if self.update_pending()
            || Registry::new(&path).get(provider.id()).ok()?.as_ref() != Some(provider)
        {
            return None;
        }
        Some(record(
            self.lock()
                .health
                .entry(provider.id().to_owned())
                .or_default(),
        ))
    }

    pub(in crate::worker) fn observe(&self, provider: &Provider, result: Result<(), &'static str>) {
        if self.record_current(provider, |health| health.observe(result)) == Some(true) {
            self.wake_lanes();
        }
    }

    pub(super) fn retry(
        &self,
        key: WorkKey,
        provider: &Provider,
        admission: Admission,
        error: ApiErrorKind,
    ) {
        self.retry_provider(
            provider,
            admission.revision,
            error,
            Some((Some(key), admission.at)),
        );
    }

    /// Starts or lengthens the wait before the Provider is called again. Every
    /// background thread checks the same wait before it admits a call.
    pub(super) fn retry_provider(
        &self,
        provider: &Provider,
        revision: i64,
        error: ApiErrorKind,
        background: Option<(Option<WorkKey>, Instant)>,
    ) -> &'static str {
        let code = failure_code(error);
        let Some(changed) = self.record_current(provider, |health| {
            health.record_failure(revision, error, background.map(|(_, at)| at))
        }) else {
            return code;
        };
        if changed && error != ApiErrorKind::Cancelled {
            let message = if error == ApiErrorKind::Authentication {
                "Provider refused authentication; work paused until a successful call or configuration change".to_owned()
            } else {
                memnive_core::ApiError::from(error).to_string()
            };
            self.log(background.and_then(|(key, _)| key), code, &message);
        }
        // Publish the retry deadline to every lane, including the one that
        // just observed the failure. They can sleep until it is due.
        if background.is_some() || error == ApiErrorKind::Authentication {
            self.wake_lanes();
        }
        code
    }

    pub(super) fn success(&self, provider: &Provider, admitted: Option<Instant>) {
        if self.record_current(provider, |health| health.record_success(admitted)) == Some(true) {
            self.wake_lanes();
        }
    }

    pub(in crate::worker) fn observation(&self, provider: &Provider, revision: i64) -> Value {
        if self.credential(provider, &Value::Null).is_err() {
            return json!({"state":"disabled","failureCode":"CREDENTIAL_MISSING"});
        }
        let state = self.lock();
        let Some(health) = state.health.get(provider.id()) else {
            return json!({"state":"unknown"});
        };
        let mut value = json!({"state":if health.failure.is_some() {"error"} else {"ok"}});
        for (field, time) in [
            ("lastCallAt", &health.last_call),
            ("lastSuccessAt", &health.last_success),
            ("lastFailureAt", &health.last_failure),
        ] {
            if let Some(time) = time {
                value[field] = json!(time);
            }
        }
        if state.authentication_block(provider, revision) {
            value["state"] = json!("disabled");
            value["failureCode"] = json!("AUTHENTICATION_FAILED");
        } else if let Some(code) = health.failure {
            value["failureCode"] = json!(code);
        }
        value
    }
}

impl Health {
    /// Returns whether the API failure changed since the previous call.
    fn record_failure(
        &mut self,
        revision: i64,
        error: ApiErrorKind,
        admitted: Option<Instant>,
    ) -> bool {
        let code = failure_code(error);
        let changed = self.last_api_error.replace(error) != Some(error);
        self.observe(Err(code));
        if error == ApiErrorKind::Authentication {
            self.authentication_revision = self.authentication_revision.max(Some(revision));
        }
        let retry = if admitted.is_some() {
            &mut self.retry
        } else {
            &mut self.query_retry
        };
        // Configuration revisions only grow. A call admitted under an older
        // revision must not replace the wait of a newer one, while a newer
        // revision's failure starts its own wait.
        if !retry
            .as_ref()
            .is_some_and(|retry| retry.revision >= revision && retry.began_after(admitted))
        {
            let previous = retry
                .as_ref()
                .filter(|retry| retry.revision == revision)
                .map_or(Duration::ZERO, |retry| retry.backoff);
            let backoff = next_backoff(previous);
            let started = Instant::now();
            *retry = Some(Retry {
                revision,
                backoff,
                started,
                until: started + backoff,
                next_attempt: (Utc::now() + backoff).to_rfc3339_opts(SecondsFormat::Millis, true),
                failure: code,
            });
        }
        changed
    }

    fn record_success(&mut self, admitted: Option<Instant>) -> bool {
        // The wait, and an authentication block that started it, stay.
        if self
            .retry
            .as_ref()
            .is_some_and(|retry| retry.began_after(admitted))
        {
            return false;
        }
        self.observe(Ok(()))
    }

    /// Returns whether this observation released the background lanes' wait.
    fn observe(&mut self, result: Result<(), &'static str>) -> bool {
        let resumed =
            result.is_ok() && (self.retry.is_some() || self.authentication_revision.is_some());
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        self.last_call = Some(now.clone());
        self.failure = result.err();
        if self.failure.is_some() {
            self.last_failure = Some(now);
        } else {
            self.last_success = Some(now);
            self.retry = None;
            self.query_retry = None;
            self.authentication_revision = None;
            self.last_api_error = None;
        }
        resumed
    }
}

impl State {
    pub(in crate::worker) fn clear_health(&mut self, provider_id: &str) {
        self.health.remove(provider_id);
    }

    pub(super) fn authentication_block(&self, provider: &Provider, revision: i64) -> bool {
        self.health
            .get(provider.id())
            .is_some_and(|health| health.authentication_revision == Some(revision))
    }

    pub(super) fn suspended(&self, provider: &Provider, revision: i64) -> bool {
        self.authentication_block(provider, revision)
            || self.next_attempt(provider, revision).is_some()
    }

    pub(in crate::worker) fn blocked(
        &self,
        provider: &Provider,
        revision: i64,
    ) -> Option<&'static str> {
        self.authentication_block(provider, revision)
            .then_some("AUTHENTICATION_FAILED")
    }

    pub(in crate::worker) fn next_attempt(
        &self,
        provider: &Provider,
        revision: i64,
    ) -> Option<&str> {
        self.pending_retry(provider, revision)
            .map(|retry| retry.next_attempt.as_str())
    }

    pub(in crate::worker) fn can_wait_for_learning(
        &self,
        provider: &Provider,
        revision: i64,
    ) -> bool {
        !self.authentication_block(provider, revision)
            && !self
                .health
                .get(provider.id())
                .and_then(|health| health.retry.as_ref())
                .is_some_and(|r| r.revision == revision && r.backoff >= MAX_BACKOFF)
    }

    pub(super) fn check_query(
        &self,
        provider: &Provider,
        revision: i64,
    ) -> Result<(), &'static str> {
        if let Some(reason) = self.blocked(provider, revision) {
            return Err(reason);
        }
        if let Some(retry) = self
            .health
            .get(provider.id())
            .and_then(|health| health.query_retry.as_ref())
            .filter(|retry| retry.is_pending(revision))
        {
            return Err(retry.failure);
        }
        Ok(())
    }

    pub(super) fn retry_delay(&self, provider: &Provider, revision: i64) -> Option<Duration> {
        self.pending_retry(provider, revision)
            .map(|retry| retry.until.saturating_duration_since(Instant::now()))
    }

    fn pending_retry(&self, provider: &Provider, revision: i64) -> Option<&Retry> {
        let health = self.health.get(provider.id())?;
        health.retry.as_ref().filter(|retry| {
            health.authentication_revision != Some(revision) && retry.is_pending(revision)
        })
    }
}

#[cfg(test)]
impl State {
    /// When the shared wait before calling `provider` again started and ends.
    pub(in crate::worker) fn retry_window(
        &self,
        provider: &Provider,
    ) -> Option<(Instant, Instant)> {
        let retry = self.health.get(provider.id())?.retry.as_ref()?;
        Some((retry.started, retry.until))
    }
}

pub(in crate::worker) fn failure_code(error: ApiErrorKind) -> &'static str {
    match error {
        ApiErrorKind::Authentication => "AUTHENTICATION_FAILED",
        ApiErrorKind::Connection => "CONNECTION_FAILED",
        ApiErrorKind::Timeout => "TIMEOUT",
        ApiErrorKind::InvalidResponse => "INVALID_RESPONSE",
        ApiErrorKind::HttpStatus(404) => "MODEL_UNAVAILABLE",
        ApiErrorKind::HttpStatus(_) => "HTTP_ERROR",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_and_background_retries_have_independent_windows() {
        let mut health = Health::default();
        let admitted = Instant::now();
        health.record_failure(1, ApiErrorKind::Timeout, Some(admitted));
        health.record_failure(1, ApiErrorKind::Connection, None);
        health.record_failure(1, ApiErrorKind::Connection, None);
        let background = health.retry.as_ref().unwrap();
        assert_eq!(background.backoff, Duration::from_secs(1));
        assert_eq!(background.failure, "TIMEOUT");
        let query = health.query_retry.as_ref().unwrap();
        assert_eq!(query.backoff, Duration::from_secs(2));
        assert_eq!(query.failure, "CONNECTION_FAILED");
        assert!(!health.record_success(Some(admitted)));
        assert!(health.record_success(None));
        assert!(health.retry.is_none() && health.query_retry.is_none());
    }
}
