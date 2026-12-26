use memnive_core::{Cancel, Core};
use std::sync::{Arc, Condvar, Mutex, Weak};

#[derive(Clone, Default)]
pub(super) struct CoreJobs(Arc<(Mutex<State>, Condvar)>);

#[derive(Default)]
struct State {
    admitted: Option<(Weak<Core>, Cancel)>,
    active: usize,
    draining: bool,
}

impl CoreJobs {
    // Background workers keep this handle. Borrow Core only for one job via
    // run; observe its Cancel through the last write and release it on return.
    pub(super) fn run(&self, job: impl FnOnce(&Core, &Cancel)) {
        let (state, _) = &*self.0;
        let mut state = state.lock().expect("Core jobs lock");
        if state.draining {
            return;
        }
        let Some((core, cancel)) = &state.admitted else {
            return;
        };
        let Some(core) = core.upgrade() else {
            return;
        };
        let active = Active {
            jobs: self,
            core: Some(core),
        };
        let cancel = cancel.clone();
        state.active += 1;
        drop(state);
        job(active.core.as_deref().expect("active Core"), &cancel);
    }

    // A learning step owns no database handle. Pause cancels new calls
    // without waiting for the dispatcher to settle an existing lease.
    pub(super) fn cancel_token(&self) -> Option<Cancel> {
        let state = self.0.0.lock().expect("Core jobs lock");
        if state.draining {
            return None;
        }
        state.admitted.as_ref().map(|(_, cancel)| cancel.clone())
    }

    pub(super) fn set_draining(&self, draining: bool) {
        self.0.0.lock().expect("Core jobs lock").draining = draining;
    }

    pub(super) fn is_drained(&self) -> bool {
        self.0.0.lock().expect("Core jobs lock").active == 0
    }

    // Shutdown and restore both close admission, cancel and wait here before
    // dropping Storage. Resume publishes the newly opened Core.
    pub(super) fn pause(&self) {
        let (state, drained) = &*self.0;
        let mut state = state.lock().expect("Core jobs lock");
        if let Some((_, cancel)) = state.admitted.take() {
            cancel.cancel();
        }
        let _drained = drained
            .wait_while(state, |state| state.active != 0)
            .expect("Core jobs lock");
    }

    pub(super) fn resume(&self, core: &Arc<Core>) {
        let (state, _) = &*self.0;
        let mut state = state.lock().expect("Core jobs lock");
        state.admitted = Some((Arc::downgrade(core), Cancel::new()));
    }
}

struct Active<'a> {
    jobs: &'a CoreJobs,
    core: Option<Arc<Core>>,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        drop(self.core.take());
        let (state, drained) = &*self.jobs.0;
        let mut state = state.lock().expect("Core jobs lock");
        state.active -= 1;
        drained.notify_all();
    }
}
