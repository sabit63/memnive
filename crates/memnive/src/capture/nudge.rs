use super::{Store, invalid_record};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs::File, io};

const PROMPT_THRESHOLD: u32 = 3;
const SESSION_LIMIT: usize = 64;
const FILE_LIMIT: u64 = 64 * 1024;
const STATE_VERSION: u8 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NudgeState {
    version: u8,
    next: u64,
    sessions: BTreeMap<String, NudgeSession>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NudgeSession {
    prompts: u32,
    touched: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NudgeUpdate {
    QueuedPrompt,
    StateChange,
}

impl Store {
    pub(super) fn count_queued_prompt(&self, source: &str, session: &str) -> io::Result<()> {
        self.update_nudge(source, session, NudgeUpdate::QueuedPrompt, |entry| {
            entry.prompts = entry.prompts.saturating_add(1).min(PROMPT_THRESHOLD);
            Ok(())
        })
    }

    pub fn take_nudge(&self, source: &str, session: &str, write_scope: &str) -> io::Result<bool> {
        let Some(_lock) = self.lock_existing_nudges()? else {
            return Ok(false);
        };
        self.update_nudge(source, session, NudgeUpdate::StateChange, |entry| {
            if entry.prompts < PROMPT_THRESHOLD {
                return Ok(false);
            }
            let policy = self.policy()?;
            if policy
                .scopes
                .iter()
                .any(|scope| scope.scope.name == write_scope)
            {
                return Ok(false);
            }
            entry.prompts = 0;
            Ok(true)
        })
    }

    pub fn reset_nudge_prompts(&self, source: &str, session: &str) -> io::Result<()> {
        let Some(_lock) = self.lock_existing_nudges()? else {
            return Ok(());
        };
        self.update_nudge(source, session, NudgeUpdate::StateChange, |entry| {
            entry.prompts = 0;
            Ok(())
        })
    }

    fn lock_existing_nudges(&self) -> io::Result<Option<File>> {
        if self.shared.join("nudge.json").try_exists()? {
            self.lock().map(Some)
        } else {
            Ok(None)
        }
    }

    fn update_nudge<T>(
        &self,
        source: &str,
        session: &str,
        activity: NudgeUpdate,
        update: impl FnOnce(&mut NudgeSession) -> io::Result<T>,
    ) -> io::Result<T> {
        let key = self.session_digest("capture-nudge-session-v1", source, session)?;
        let path = self.shared.join("nudge.json");
        let mut state = match self.read::<NudgeState>(&path, FILE_LIMIT) {
            Ok(state) if state.version == STATE_VERSION => state,
            Err(e) if e.kind() != io::ErrorKind::NotFound && !invalid_record(&e) => return Err(e),
            _ => NudgeState {
                version: STATE_VERSION,
                next: 0,
                sessions: BTreeMap::new(),
            },
        };
        let entry = state.sessions.entry(key).or_default();
        let previous = entry.clone();
        let result = update(entry)?;
        let refresh =
            activity == NudgeUpdate::QueuedPrompt && entry.touched != state.next.saturating_sub(1);
        if *entry != previous || refresh {
            entry.touched = state.next;
            state.next = state.next.saturating_add(1);
            if state.sessions.len() > SESSION_LIMIT
                && let Some((oldest, _)) =
                    state.sessions.iter().min_by_key(|(_, entry)| entry.touched)
            {
                let oldest = oldest.clone();
                state.sessions.remove(&oldest);
            }
            self.write(&path, &state)?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Content, PermissionSource, Policy, PolicyScope, Record, Scope};
    use serde_json::{Value, json};
    use std::{fs, path::Path};
    use tempfile::TempDir;
    use uuid::Uuid;

    const SOURCE: &str = "claude-code";
    const SESSION: &str = "external-session-id";
    const TURN: &str = "external-turn-id";

    fn fixture() -> (TempDir, Store) {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        store
            .publish(&Policy {
                persona_generation: None,
                scopes: vec![PolicyScope {
                    allow_capture: true,
                    scope: Scope {
                        id: Uuid::now_v7(),
                        name: "log".into(),
                        epoch: "epoch".into(),
                    },
                }],
            })
            .unwrap();
        (home, store)
    }

    fn hello() -> Value {
        json!({"memoryAccess": {
            "readScopes": ["log"], "writeScopes": [],
            "captureScope": "log"
        }})
    }

    fn prompt(directory: &Path, session: &str) -> Record {
        Record {
            directory: directory.to_str().unwrap().into(),
            session: session.into(),
            source: SOURCE.into(),
            turn: TURN.into(),
            body: Content::User {
                content: "user prompt".into(),
            },
        }
    }

    fn enqueue_prompt(store: &Store, session: &str) {
        let result = store
            .enqueue(
                PermissionSource::MemniveDirectories,
                &hello(),
                &prompt(&store.root, session),
            )
            .unwrap();
        assert_eq!(result["status"], "queued");
    }

    fn count_three(store: &Store) {
        for _ in 0..3 {
            enqueue_prompt(store, SESSION);
        }
    }

    #[test]
    fn every_third_queued_prompt_allows_one_nudge() {
        let (_home, store) = fixture();
        for _ in 0..2 {
            for expected in [false, false, true] {
                enqueue_prompt(&store, SESSION);
                assert_eq!(
                    store.take_nudge(SOURCE, SESSION, "knowledge").unwrap(),
                    expected
                );
            }
            assert!(!store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
        }
    }

    #[test]
    fn additional_prompts_at_the_threshold_leave_state_untouched() {
        let (_home, store) = fixture();
        count_three(&store);
        let path = store.root.join("nudge.json");
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let full = fs::read(&path).unwrap();
        enqueue_prompt(&store, SESSION);
        assert_eq!(fs::read(&path).unwrap(), full);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert!(store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
    }

    #[test]
    fn assistant_and_forget_enqueues_leave_nudge_state_unchanged() {
        let (_home, store) = fixture();
        enqueue_prompt(&store, SESSION);
        let path = store.root.join("nudge.json");
        let state = fs::read(&path).unwrap();
        for body in [
            Content::Assistant {
                content: "response".into(),
            },
            Content::ForgetTurn,
        ] {
            let record = Record {
                body,
                ..prompt(&store.root, SESSION)
            };
            let result = store
                .enqueue(PermissionSource::MemniveDirectories, &hello(), &record)
                .unwrap();
            assert_eq!(result["status"], "queued");
            assert_eq!(fs::read(&path).unwrap(), state);
        }
    }

    #[test]
    fn skipped_prompts_do_not_create_nudge_state() {
        let (home, store) = fixture();
        let mut policy = store.policy().unwrap();
        policy.scopes[0].allow_capture = false;
        store.publish(&policy).unwrap();
        let result = store
            .enqueue(
                PermissionSource::MemniveDirectories,
                &hello(),
                &prompt(home.path(), SESSION),
            )
            .unwrap();
        assert_eq!(result["status"], "skipped");
        assert!(!store.root.join("nudge.json").exists());
    }

    #[test]
    fn a_nudge_state_error_leaves_the_prompt_queued() {
        let (_home, store) = fixture();
        fs::create_dir(store.root.join("nudge.json")).unwrap();
        enqueue_prompt(&store, SESSION);
        assert_eq!(fs::read_dir(store.root.join("pending")).unwrap().count(), 1);
    }

    #[test]
    fn resetting_changes_only_counts_for_the_matching_session() {
        let (_home, store) = fixture();
        count_three(&store);
        let path = store.root.join("nudge.json");
        let full = fs::read(&path).unwrap();
        store.reset_nudge_prompts("codex", SESSION).unwrap();
        store.reset_nudge_prompts(SOURCE, "absent-session").unwrap();
        assert_eq!(fs::read(&path).unwrap(), full);
        store.reset_nudge_prompts(SOURCE, SESSION).unwrap();
        assert!(!store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
        let reset = fs::read(&path).unwrap();
        store.reset_nudge_prompts(SOURCE, SESSION).unwrap();
        assert_eq!(fs::read(&path).unwrap(), reset);
        enqueue_prompt(&store, SESSION);
        enqueue_prompt(&store, SESSION);
        assert!(!store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
    }

    #[test]
    fn absent_nudges_leave_the_capture_directory_absent() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        assert!(!store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
        store.reset_nudge_prompts(SOURCE, SESSION).unwrap();
        assert!(!store.root.exists());
    }

    #[test]
    fn a_fourth_prompt_keeps_its_session_when_the_sixty_fifth_is_added() {
        let (_home, store) = fixture();
        for _ in 0..PROMPT_THRESHOLD {
            enqueue_prompt(&store, "0");
        }
        for i in 1..64 {
            enqueue_prompt(&store, &i.to_string());
        }
        enqueue_prompt(&store, "0");
        enqueue_prompt(&store, "64");
        let state: NudgeState = store
            .read(&store.root.join("nudge.json"), FILE_LIMIT)
            .unwrap();
        let key = |session| {
            store
                .session_digest("capture-nudge-session-v1", SOURCE, session)
                .unwrap()
        };
        assert_eq!(state.sessions.len(), 64);
        assert_eq!(state.sessions[&key("0")].prompts, PROMPT_THRESHOLD);
        assert_eq!(state.sessions[&key("64")].prompts, 1);
        assert!(!state.sessions.contains_key(&key("1")));
    }

    #[test]
    fn invalid_nudge_files_restart_on_the_next_counted_prompt() {
        let (_home, store) = fixture();
        count_three(&store);
        let path = store.root.join("nudge.json");
        let signed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut payload = signed["payload"].clone();
        payload["unexpected"] = json!(true);
        store.write(&path, &payload).unwrap();
        let bad_shape = fs::read(&path).unwrap();
        let mut payload = signed["payload"].clone();
        payload["version"] = json!(2);
        store.write(&path, &payload).unwrap();
        let bad_version = fs::read(&path).unwrap();
        for corrupt in [bad_shape, bad_version] {
            fs::write(&path, corrupt).unwrap();
            assert!(!store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
            count_three(&store);
            assert!(store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
        }
    }

    #[test]
    fn missing_keys_and_busy_locks_leave_nudge_state_intact() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let error = store
            .enqueue(
                PermissionSource::MemniveDirectories,
                &hello(),
                &prompt(home.path(), SESSION),
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "CAPTURE_KEY_UNAVAILABLE");
        assert!(!store.root.join("nudge.json").exists());

        let (home, store) = fixture();
        let store = store.with_lock_timeout(std::time::Duration::from_millis(50));
        count_three(&store);
        let path = store.root.join("nudge.json");
        let full = fs::read(&path).unwrap();
        {
            let _lock = store.lock().unwrap();
            assert_eq!(
                store
                    .take_nudge(SOURCE, SESSION, "knowledge")
                    .unwrap_err()
                    .to_string(),
                "CAPTURE_QUEUE_BUSY"
            );
            assert_eq!(
                store
                    .reset_nudge_prompts(SOURCE, SESSION)
                    .unwrap_err()
                    .to_string(),
                "CAPTURE_QUEUE_BUSY"
            );
        }
        fs::rename(
            home.path().join(".memnive/keys"),
            home.path().join("original-keys"),
        )
        .unwrap();
        assert!(store.reset_nudge_prompts(SOURCE, SESSION).is_err());
        assert_eq!(fs::read(&path).unwrap(), full);
    }

    #[test]
    fn log_write_scope_and_unreadable_policy_leave_the_nudge_due() {
        let (_home, store) = fixture();
        count_three(&store);
        assert!(!store.take_nudge(SOURCE, SESSION, "log").unwrap());
        let path = store.root.join("policy.json");
        let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let original_policy = serde_json::from_value(policy["payload"].clone()).unwrap();
        policy["payload"]["scopes"] = json!([]);
        fs::write(&path, serde_json::to_vec(&policy).unwrap()).unwrap();
        assert!(store.take_nudge(SOURCE, SESSION, "knowledge").is_err());
        fs::remove_file(&path).unwrap();
        assert!(store.take_nudge(SOURCE, SESSION, "knowledge").is_err());
        store.publish(&original_policy).unwrap();
        assert!(store.take_nudge(SOURCE, SESSION, "knowledge").unwrap());
    }

    #[test]
    fn nudge_state_keys_sessions_by_digest() {
        let (_home, store) = fixture();
        enqueue_prompt(&store, SESSION);
        let path = store.root.join("nudge.json");
        assert!(!fs::read_to_string(&path).unwrap().contains(SESSION));
    }
}
