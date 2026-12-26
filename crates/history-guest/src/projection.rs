//! Only these fields cross the untrusted JSON/Wasm boundary.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Projection {
    Metadata {
        id: String,
        cwd: String,
        timestamp: String,
        session_id: Option<String>,
        source: Option<String>,
        originator: Option<String>,
        thread_source: Option<String>,
        session_mismatch: bool,
    },
    Context {
        cwd: Option<String>,
    },
    Started {
        turn: Option<String>,
    },
    Complete {
        turn: Option<String>,
        timestamp: Option<String>,
    },
    Forget {
        turn: Option<String>,
        thread: Option<String>,
    },
    Message {
        speaker: String,
        content: Option<String>,
        timestamp: Option<String>,
        media: usize,
        item: bool,
        turn: Option<String>,
        thread: Option<String>,
    },
    Issue {
        reason: String,
    },
}

#[cfg(any(target_arch = "wasm32", test))]
pub use decode::project;

#[cfg(any(target_arch = "wasm32", test))]
mod decode {
    use super::super::input::{self, Discard, Elements, Field, Members, fields};
    use super::Projection;

    fields!(Record {
        "type" => kind: Field<'a>,
        "timestamp" => timestamp: Field<'a>,
        "payload" => payload: Field<'a, Payload<'a>>,
    });
    fields!(Payload {
        "type" => kind: Field<'a>,
        "id" => id: Field<'a>,
        "cwd" => cwd: Field<'a>,
        "timestamp" => timestamp: Field<'a>,
        "session_id" => session_id: Field<'a>,
        "source" => source: Field<'a>,
        "originator" => originator: Field<'a>,
        "thread_source" => thread_source: Field<'a>,
        "parent_thread_id" => parent_thread_id: Field<'a>,
        "agent_path" => agent_path: Field<'a>,
        "agent_role" => agent_role: Field<'a>,
        "forked_from_id" => forked_from_id: Field<'a>,
        "turn_id" => turn_id: Field<'a>,
        "thread_id" => thread_id: Field<'a>,
        "phase" => phase: Field<'a>,
        "item" => item: Field<'a, Item<'a>>,
        "message" => message: Field<'a>,
        "images" => images: Field<'a>,
        "local_images" => local_images: Field<'a>,
        "attachments" => attachments: Field<'a>,
    });
    fields!(Item {
        "type" => kind: Field<'a>,
        "phase" => phase: Field<'a>,
        "server" => server: Field<'a>,
        "tool" => tool: Field<'a>,
        "content" => content: Field<'a, Discard, ItemContent>,
    });
    fields!(Block { "type" => kind: Field<'a>, "text" => text: Field<'a> });

    fn nonempty(field: &Field<'_>) -> Option<String> {
        field
            .text()
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 4096)
            .map(str::to_owned)
    }

    struct ItemContent(Option<(String, usize)>);

    impl<'de> Elements<'de> for ItemContent {
        fn read<S: serde::de::SeqAccess<'de>>(mut seq: S) -> Result<Self, S::Error> {
            let mut text = String::new();
            let mut media = 0;
            while let Some(field) = seq.next_element::<Field<Block>>()? {
                let block = field.object();
                match block.and_then(|b| b.kind.text()) {
                    Some("text" | "Text") => {
                        if let Some(part) = block.and_then(|b| b.text.text()) {
                            text.push_str(part);
                            continue;
                        }
                    }
                    Some("image" | "local_image") => {
                        media += 1;
                        continue;
                    }
                    Some(_) => continue,
                    None => {}
                }
                while seq.next_element::<Discard>()?.is_some() {}
                return Ok(Self(None));
            }
            Ok(Self(Some((text, media))))
        }
    }

    pub fn project(bytes: &[u8]) -> Projection {
        let issue = |reason: &str| Projection::Issue {
            reason: reason.into(),
        };
        let Ok(record) = serde_json::from_slice::<Record>(bytes) else {
            return issue("RECORD_INVALID");
        };
        let kind = record.kind.text();
        let Field::Object(p) = record.payload else {
            return issue(if kind == Some("session_meta") {
                "FILE_INVALID"
            } else {
                "RECORD_INVALID"
            });
        };
        let timestamp = || record.timestamp.text().map(str::to_owned);
        match kind {
            Some("session_meta") => {
                if [
                    &p.parent_thread_id,
                    &p.agent_path,
                    &p.agent_role,
                    &p.forked_from_id,
                ]
                .iter()
                .any(|f| f.nonnull())
                    || matches!(p.source, Field::Object(_) | Field::Array(_) | Field::Null)
                {
                    return issue("CHILD_TASK");
                }
                let (Some(id), Some(cwd), Some(time)) =
                    (nonempty(&p.id), nonempty(&p.cwd), p.timestamp.text())
                else {
                    return issue("FILE_INVALID");
                };
                Projection::Metadata {
                    session_mismatch: p.session_id.nonnull() && p.session_id.text() != Some(&id),
                    id,
                    cwd,
                    timestamp: time.to_owned(),
                    session_id: nonempty(&p.session_id),
                    source: p.source.text().map(str::to_owned),
                    originator: p.originator.text().map(str::to_owned),
                    thread_source: p
                        .thread_source
                        .nonnull()
                        .then(|| p.thread_source.text().unwrap_or_default().to_owned()),
                }
            }
            Some("turn_context") => Projection::Context {
                cwd: nonempty(&p.cwd),
            },
            Some("event_msg") => {
                let item = match p.kind.text() {
                    Some("task_started") => {
                        return Projection::Started {
                            turn: nonempty(&p.turn_id),
                        };
                    }
                    Some("task_complete") => {
                        return Projection::Complete {
                            turn: p.turn_id.text().map(str::to_owned),
                            timestamp: timestamp(),
                        };
                    }
                    Some("item_completed") => match p.item {
                        Field::Object(item) => Some(item),
                        _ => None,
                    },
                    _ => None,
                };
                if item.as_ref().is_some_and(|i| {
                    i.kind.text() == Some("McpToolCall")
                        && matches!(
                            (i.server.text(), i.tool.text()),
                            (Some("memnive"), Some("memory_forget"))
                                | (Some("psynive"), Some("forget_search" | "forget"))
                        )
                }) {
                    return Projection::Forget {
                        turn: nonempty(&p.turn_id),
                        thread: nonempty(&p.thread_id),
                    };
                }
                let (kind, phase) = item
                    .as_ref()
                    .map_or((&p.kind, &p.phase), |i| (&i.kind, &i.phase));
                let speaker = match (kind.text(), phase.text()) {
                    (Some("user_message" | "UserMessage"), _) => "user",
                    (Some("agent_message" | "AgentMessage"), Some("final_answer")) => "assistant",
                    _ => return issue("RECORD_UNSUPPORTED"),
                };
                let is_item = item.is_some();
                let (content, media) = if let Some(i) = item {
                    match i.content {
                        Field::Array(ItemContent(Some((text, media)))) => (Some(text), media),
                        _ => (None, 0),
                    }
                } else {
                    (
                        p.message.text().map(str::to_owned),
                        [&p.images, &p.local_images, &p.attachments]
                            .iter()
                            .filter_map(|f| f.array())
                            .map(|count| count.0)
                            .sum(),
                    )
                };
                Projection::Message {
                    speaker: speaker.into(),
                    content,
                    timestamp: timestamp(),
                    media,
                    item: is_item,
                    turn: p.turn_id.text().map(str::to_owned),
                    thread: p.thread_id.text().map(str::to_owned),
                }
            }
            _ => issue("RECORD_UNSUPPORTED"),
        }
    }
}
