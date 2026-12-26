//! Gemini supplies a session ID but no turn ID, even on tool events.
use super::{Store, invalid_record};
use serde::{Deserialize, Serialize};
use std::io;

const SESSION_LIMIT: usize = 256;
const FILE_LIMIT: u64 = 128 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    session: String,
    id: String,
    prompt: String,
}

#[derive(Clone, Copy)]
pub(crate) enum Phase<'a> {
    Begin(&'a str),
    Tool,
    End(&'a str),
}

impl Store {
    /// One active turn per session and working directory. Bind the original
    /// prompt to this ID without keeping a second copy of its text.
    pub(crate) fn gemini_turn(
        &self,
        session: &str,
        directory: &str,
        phase: Phase<'_>,
    ) -> io::Result<Option<String>> {
        let session = self.mac(&("gemini-session-v1", session, directory))?;
        let prompt_key = |id: &str, prompt: &str| self.mac(&("gemini-prompt-v1", id, prompt));
        let path = self.shared.join("gemini-turns.v1.json");
        // Tool only reads the atomically replaced, signed mapping. A forget
        // must be able to reach admission while a snapshot holds queue.lock.
        let _lock = (!matches!(phase, Phase::Tool))
            .then(|| self.lock())
            .transpose()?;
        let mut turns = match self.read::<Vec<Turn>>(&path, FILE_LIMIT) {
            Ok(turns) => turns,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    || (!matches!(phase, Phase::Tool) && invalid_record(&e)) =>
            {
                Vec::new()
            }
            Err(e) => return Err(e),
        };
        let active = turns.iter().position(|t| t.session == session);
        let id = match phase {
            Phase::Begin(prompt) => {
                // A cancelled turn may never receive AfterAgent.
                if let Some(index) = active {
                    turns.remove(index);
                }
                if turns.len() >= SESSION_LIMIT {
                    turns.remove(0);
                }
                let id = uuid::Uuid::now_v7().to_string();
                turns.push(Turn {
                    session,
                    prompt: prompt_key(&id, prompt)?,
                    id: id.clone(),
                });
                id
            }
            Phase::Tool => return Ok(active.map(|index| turns[index].id.clone())),
            Phase::End(prompt) => {
                let Some(index) = active else { return Ok(None) };
                let turn = turns.remove(index);
                if turn.prompt != prompt_key(&turn.id, prompt)? {
                    return Ok(None);
                }
                turn.id
            }
        };
        self.write(&path, &turns)?;
        Ok(Some(id))
    }
}

#[cfg(test)]
mod tests {
    use super::{Phase::*, Store};

    #[test]
    fn evicted_forget_cannot_use_another_sessions_turn() {
        use crate::hook::{Rejection, gemini};
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        store
            .gemini_turn("0", "/project", Begin("question"))
            .unwrap();
        let path = store.shared.join("gemini-turns.v1.json");
        let mut turns = store
            .read::<Vec<super::Turn>>(&path, super::FILE_LIMIT)
            .unwrap();
        for index in 1..super::SESSION_LIMIT {
            turns.push(super::Turn {
                session: format!("other-{index}"),
                id: uuid::Uuid::now_v7().to_string(),
                prompt: "unrelated".into(),
            });
        }
        store.write(&path, &turns).unwrap();
        assert!(store.gemini_turn("0", "/project", Tool).unwrap().is_some());
        store
            .gemini_turn("1", "/project", Begin("question"))
            .unwrap();
        let input = serde_json::json!({"cwd":"/project","session_id":"0","hook_event_name":"BeforeTool","tool_name":gemini::FORGET});
        assert_eq!(
            gemini::normalize(&store, &input).err(),
            Some(Rejection::GeminiForgetTurnMissing)
        );
        assert!(store.gemini_turn("1", "/project", Tool).unwrap().is_some());
    }

    #[test]
    fn gemini_turns_require_a_matching_session_directory_and_original_prompt() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        let turn =
            |session, directory, phase| store.gemini_turn(session, directory, phase).unwrap();
        let first = turn("one", "/project", Begin("private question")).unwrap();
        assert_eq!(turn("one", "/other", Tool), None);
        assert_eq!(turn("two", "/project", Tool), None);
        let second = turn("two", "/project", Begin("private question")).unwrap();
        assert_ne!(first, second);
        assert_eq!(turn("one", "/project", Tool).unwrap(), first);
        let next = turn("one", "/project", Begin("new question")).unwrap();
        assert_eq!(turn("one", "/project", End("private question")), None);
        assert_eq!(
            turn("two", "/project", End("private question")).unwrap(),
            second
        );
        assert_eq!(turn("one", "/project", End("new question")).unwrap(), next);
        assert_eq!(turn("one", "/project", End("new question")), None);
        assert_eq!(turn("one", "/project", Tool), None);

        let path = store.shared.join("gemini-turns.v1.json");
        let id = turn("one", "/project", Begin("private question")).unwrap();
        let signed = std::fs::read_to_string(&path).unwrap();
        assert!(!signed.contains("private question"));
        assert!(!signed.contains("/project"));
        std::fs::write(&path, signed.replace(&id, "tampered")).unwrap();
        assert!(super::invalid_record(
            &store.gemini_turn("one", "/project", Tool).unwrap_err()
        ));
        assert_eq!(turn("one", "/project", End("private question")), None);
    }
}
