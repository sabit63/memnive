use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Row {
    pub cwd: Option<String>,
    pub timestamp: Option<String>,
    pub event: Event,
}

#[derive(Serialize, Deserialize)]
pub enum Event {
    User {
        prompt: Option<String>,
        session: Option<String>,
        text: String,
    },
    Synthetic {
        prompt: Option<String>,
        uuid: Option<String>,
        session: Option<String>,
        command: Option<String>,
    },
    Assistant {
        session: Option<String>,
        id: Option<String>,
        tool: bool,
        forget: bool,
        text: String,
    },
    Complete,
    LocalCommandOutput,
    Activity,
    Ignore,
}

#[cfg(target_arch = "wasm32")]
pub use decode::project;

#[cfg(target_arch = "wasm32")]
mod decode {
    use super::super::input::{self, Discard, Elements, Field, Members, fields};
    use super::{Event, Row};

    fields!(Record {
        "cwd" => cwd: Field<'a>,
        "timestamp" => timestamp: Field<'a>,
        "type" => kind: Field<'a>,
        "subtype" => subtype: Field<'a>,
        "isSidechain" => sidechain: Field<'a>,
        "isMeta" => meta: Field<'a>,
        "isCompactSummary" => compact: Field<'a>,
        "isVisibleInTranscriptOnly" => transcript: Field<'a>,
        "origin" => origin: Field<'a, Origin<'a>>,
        "turnOrigin" => turn_origin: Field<'a>,
        "promptId" => prompt: Field<'a>,
        "uuid" => uuid: Field<'a>,
        "sessionId" => session: Field<'a>,
        "message" => message: Field<'a, Message<'a>>,
    });
    fields!(Origin { "kind" => kind: Field<'a> });
    fields!(Message {
        "id" => id: Field<'a>,
        "content" => content: Field<'a, Discard, Blocks<'a>>,
    });
    fields!(Block {
        "type" => kind: Field<'a>,
        "text" => text: Field<'a>,
        "name" => name: Field<'a>,
    });

    #[derive(Default)]
    struct Blocks<'a> {
        text: Vec<std::borrow::Cow<'a, str>>,
        after_tool: Option<usize>,
        forget: bool,
    }

    impl<'de: 'a, 'a> Elements<'de> for Blocks<'a> {
        fn read<S: serde::de::SeqAccess<'de>>(mut seq: S) -> Result<Self, S::Error> {
            let mut blocks = Self::default();
            while let Some(value) = seq.next_element::<Field<Block>>()? {
                if let Field::Object(block) = value {
                    match block.kind.text() {
                        Some("tool_use") => {
                            blocks.after_tool = Some(blocks.text.len());
                            blocks.forget |= matches!(
                                block.name.text(),
                                Some(
                                    "mcp__memnive__memory_forget"
                                        | "mcp__psynive__forget_search"
                                        | "mcp__psynive__forget"
                                )
                            );
                        }
                        Some("text") => {
                            if let Field::Text(text) = block.text
                                && !text.trim().is_empty()
                            {
                                blocks.text.push(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(blocks)
        }
    }

    pub fn project(bytes: &[u8]) -> Option<Row> {
        let row: Record = serde_json::from_slice(bytes).ok()?;
        if matches!(row.sidechain, Field::True) {
            return Some(Row {
                cwd: None,
                timestamp: None,
                event: Event::Ignore,
            });
        }
        let string = |field: &Field<'_>| field.text().filter(|s| !s.is_empty()).map(str::to_owned);
        let message = match row.message {
            Field::Object(message) => message,
            _ => Message::default(),
        };
        let synthetic = |command| Event::Synthetic {
            prompt: string(&row.prompt),
            uuid: string(&row.uuid),
            session: string(&row.session),
            command,
        };
        let event = match row.kind.text() {
            Some("user")
                if row.origin.object().and_then(|origin| origin.kind.text())
                    == Some("task-notification")
                    || row.turn_origin.text() == Some("task_notification") =>
            {
                synthetic(None)
            }
            Some("user")
                if !(matches!(row.compact, Field::True)
                    || matches!(row.transcript, Field::True)
                    || row.origin.object().and_then(|o| o.kind.text()) == Some("peer")
                    || row.turn_origin.text() == Some("host_synthetic")) =>
            {
                let body = match message.content {
                    Field::Text(text) => text.into_owned(),
                    Field::Array(blocks) => blocks.text.join("\n"),
                    _ => String::new(),
                };
                let trimmed = body.trim();
                if task_notifications(trimmed) {
                    synthetic(None)
                } else if let Some(command) = slash_command(trimmed) {
                    synthetic(Some(command))
                } else if trimmed.starts_with("<local-command-stdout>")
                    || trimmed.starts_with("<local-command-stderr>")
                {
                    Event::LocalCommandOutput
                } else if matches!(row.meta, Field::True)
                    || trimmed.is_empty()
                    || trimmed.starts_with("[Request interrupted by user]")
                    || command_display(trimmed)
                {
                    Event::Activity
                } else {
                    Event::User {
                        prompt: string(&row.prompt),
                        session: string(&row.session),
                        text: body,
                    }
                }
            }
            Some("assistant") => {
                let blocks = match message.content {
                    Field::Array(blocks) => blocks,
                    _ => Blocks::default(),
                };
                Event::Assistant {
                    session: string(&row.session),
                    id: message.id.text().map(str::to_owned),
                    tool: blocks.after_tool.is_some(),
                    forget: blocks.forget,
                    text: blocks.text[blocks.after_tool.unwrap_or(0)..].join("\n"),
                }
            }
            Some("system")
                if matches!(
                    row.subtype.text(),
                    Some("stop_hook_summary" | "turn_duration")
                ) =>
            {
                Event::Complete
            }
            Some("user" | "system" | "progress") => Event::Activity,
            _ if row.timestamp.present() => Event::Activity,
            _ => Event::Ignore,
        };
        Some(Row {
            cwd: row
                .cwd
                .present()
                .then(|| row.cwd.text().unwrap_or_default().to_owned()),
            timestamp: string(&row.timestamp),
            event,
        })
    }

    fn command_display(text: &str) -> bool {
        [
            "<command-",
            "<local-command-",
            "<bash-input>",
            "<bash-stdout>",
            "<bash-stderr>",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    }

    fn task_notifications(mut text: &str) -> bool {
        const OPEN: &str = "<task-notification>";
        const CLOSE: &str = "</task-notification>";
        while let Some(body) = text.strip_prefix(OPEN) {
            let Some((notice, tail)) = body.split_once(CLOSE) else {
                return false;
            };
            if notice.contains(OPEN) {
                return false;
            }
            text = tail.trim_start();
            if text.is_empty() {
                return true;
            }
        }
        false
    }

    fn slash_command(text: &str) -> Option<String> {
        if !text.starts_with("<command-name>") && !text.starts_with("<command-message>") {
            return None;
        }
        let (_, name) = text.split_once("<command-name>")?;
        let (name, _) = name.split_once("</command-name>")?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let args = text
            .split_once("<command-args>")
            .and_then(|(_, args)| args.strip_suffix("</command-args>"))
            .map(str::trim)
            .filter(|args| !args.is_empty());
        Some(match args {
            Some(args) => format!("{name} {args}"),
            None => name.to_owned(),
        })
    }
}
