use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Step {
    pub index: u64,
    pub created_at: Option<String>,
    pub event: Event,
    pub forget: bool,
}

#[derive(Serialize, Deserialize)]
pub enum Body {
    Text(String),
    TooLarge,
}

pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

#[cfg(any(test, target_arch = "wasm32"))]
impl Body {
    fn new(text: &str) -> Self {
        if text.len() > MAX_MESSAGE_BYTES {
            Self::TooLarge
        } else {
            Self::Text(text.into())
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum Event {
    User(Body),
    Response(Body),
    Activity,
}

#[cfg(any(test, target_arch = "wasm32"))]
pub use decode::project;

#[cfg(any(test, target_arch = "wasm32"))]
mod decode {
    use super::super::input::{self, Discard, Elements, Field, Members, fields};
    use super::{Body, Event, Step};

    fields!(Record {
        "step_index" => index: Field<'a>,
        "created_at" => created_at: Field<'a>,
        "type" => kind: Field<'a>,
        "source" => source: Field<'a>,
        "content" => content: Field<'a>,
        "tool_calls" => calls: Field<'a, Discard, Calls>,
    });
    fields!(Call {
        "name" => name: Field<'a>,
        "args" => args: Field<'a, Args<'a>>,
    });
    fields!(Args {
        "ServerName" => server: Field<'a>,
        "ToolName" => tool: Field<'a>,
    });

    #[derive(Default)]
    struct Calls {
        any: bool,
        forget: bool,
    }

    impl<'de> Elements<'de> for Calls {
        fn read<S: serde::de::SeqAccess<'de>>(mut seq: S) -> Result<Self, S::Error> {
            let mut calls = Self::default();
            while let Some(call) = seq.next_element::<Field<Call>>()? {
                calls.any = true;
                if let Field::Object(call) = call {
                    calls.forget |= match call.name.text() {
                        Some(
                            "mcp_memnive_memory_forget"
                            | "mcp_psynive_forget_search"
                            | "mcp_psynive_forget",
                        ) => true,
                        Some("call_mcp_tool") => call.args.object().is_some_and(|args| {
                            matches!(
                                (args.server.text(), args.tool.text()),
                                (Some("memnive"), Some("memory_forget"))
                                    | (Some("psynive"), Some("forget_search" | "forget"))
                            )
                        }),
                        _ => false,
                    };
                }
            }
            Ok(calls)
        }
    }

    pub fn project(bytes: &[u8]) -> Option<Step> {
        let row: Record = serde_json::from_slice(bytes).ok()?;
        let calls = row.calls.array();
        let content = row.content.text().unwrap_or_default();
        let event = match row.kind.text() {
            Some("USER_INPUT") if row.source.text() == Some("USER_EXPLICIT") => {
                let request = content
                    .split_once("<USER_REQUEST>")
                    .and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"))
                    .map_or(content, |(body, _)| body);
                Event::User(Body::new(request.trim()))
            }
            Some("PLANNER_RESPONSE")
                if !calls.is_some_and(|c| c.any) && !content.trim().is_empty() =>
            {
                Event::Response(Body::new(content))
            }
            _ => Event::Activity,
        };
        Some(Step {
            index: match row.index {
                Field::Unsigned(index) => index,
                _ => return None,
            },
            created_at: row.created_at.text().map(str::to_owned),
            event,
            forget: calls.is_some_and(|c| c.forget),
        })
    }
}
