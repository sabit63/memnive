use super::{
    FileOutput, HistoryFile, HistorySession, Input, MAX_TURN_BYTES, ParseError, PendingMessage,
    PendingTurn, Result, fail, lines, timestamp,
};
use crate::history::claude_projection::{Event, Row};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

pub(super) fn project(parser: &mut HistorySession<'_>, line: Option<&[u8]>) -> Result<Option<Row>> {
    match line.map(|bytes| parser.parse_claude(bytes)) {
        Some(Ok(row)) => Ok(row),
        None | Some(Err(ParseError::Record)) => Ok(None),
        Some(Err(ParseError::Parser)) => Err(fail("READER_FAILED")),
    }
}

pub(super) fn launch_directory(cwd: Option<String>, path: &Path) -> Result<String> {
    let cwd = cwd
        .filter(|cwd| Path::new(cwd).is_absolute())
        .ok_or_else(|| fail("LAUNCH_DIRECTORY_UNKNOWN"))?;
    let encoded: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if path.parent().and_then(Path::file_name) != Some(encoded.as_ref()) {
        return Err(fail("LAUNCH_DIRECTORY_UNKNOWN"));
    }
    Ok(cwd)
}

enum TurnKind {
    Human,
    // Storage uses a per-row key; this ID is only for matching a later input.
    Synthetic {
        prompt_id: Option<String>,
        is_command: bool,
    },
}

struct Turn {
    pending: PendingTurn<'static>,
    kind: TurnKind,
    reply_session: String,
    replies: BTreeMap<String, String>,
    reply_id: Option<String>,
    reply_at: String,
    reply_bytes: usize,
    last_at: String,
    ended_at: Option<String>,
    invalid_time: bool,
    invalid_record: bool,
    forget: bool,
}

impl Turn {
    fn new(id: String, kind: TurnKind) -> Self {
        Self {
            pending: PendingTurn::new(id),
            kind,
            reply_session: String::new(),
            replies: BTreeMap::new(),
            reply_id: None,
            reply_at: String::new(),
            reply_bytes: 0,
            last_at: String::new(),
            ended_at: None,
            invalid_time: false,
            invalid_record: false,
            forget: false,
        }
    }

    fn contains_synthetic(&self, prompt: Option<&str>) -> bool {
        let open_prompt = match &self.kind {
            TurnKind::Human => Some(self.pending.id.as_str()),
            TurnKind::Synthetic { prompt_id, .. } => prompt_id.as_deref(),
        };
        self.ended_at.is_none() && prompt.is_some() && prompt == open_prompt
    }

    fn assistant(&mut self, session: Option<String>, id: Option<String>, tool: bool, text: &str) {
        if tool {
            self.replies.clear();
            self.reply_id = None;
            self.reply_bytes = 0;
        }
        if text.is_empty() {
            if id.is_some() && id == self.reply_id {
                self.reply_session = session.unwrap_or_default();
                self.reply_at.clone_from(&self.last_at);
            }
            return;
        }
        let anonymous = id.is_none();
        let id = id.unwrap_or_default();
        let value = self.replies.entry(id.clone()).or_insert_with(|| {
            self.reply_bytes += id.len() + size_of::<(String, String)>();
            String::new()
        });
        self.reply_bytes -= value.capacity();
        if anonymous {
            value.clear();
        }
        if !value.is_empty() {
            value.push('\n');
        }
        value.push_str(text);
        self.reply_bytes += value.capacity();
        self.reply_id = Some(id);
        self.reply_session = session.unwrap_or_default();
        self.reply_at.clone_from(&self.last_at);
    }

    fn accept(&mut self, event: Event, observed: Option<String>, cwd: &str, now: i64) {
        self.last_at = observed.unwrap_or_default();
        self.invalid_time |= timestamp(&self.last_at, now).is_none();
        if let Event::Assistant { forget, .. } = &event {
            self.forget |= forget;
        }
        let finished_command = matches!(event, Event::LocalCommandOutput)
            && matches!(
                self.kind,
                TurnKind::Synthetic {
                    is_command: true,
                    ..
                }
            );
        if matches!(event, Event::Complete) || finished_command {
            self.ended_at = Some(self.last_at.clone());
        }
        if self.invalid_record || self.forget || self.pending.bytes > MAX_TURN_BYTES {
            return;
        }
        match event {
            Event::User { text, session, .. }
            | Event::Synthetic {
                command: Some(text),
                session,
                ..
            } => {
                self.pending.push(PendingMessage {
                    session: session.unwrap_or_default().into(),
                    cwd: cwd.into(),
                    speaker: "user".into(),
                    content: text,
                    observed: self.last_at.clone(),
                    media: 0,
                });
            }
            Event::Assistant {
                session,
                id,
                tool,
                text,
                ..
            } => self.assistant(session, id, tool, &text),
            _ => {}
        }
        let bytes = self.pending.bytes
            + self.pending.id.capacity()
            + match &self.kind {
                TurnKind::Human => 0,
                TurnKind::Synthetic { prompt_id, .. } => {
                    prompt_id.as_ref().map_or(0, String::capacity)
                }
            }
            + self.reply_bytes
            + self.reply_session.capacity()
            + self.reply_id.as_ref().map_or(0, String::capacity)
            + self.reply_at.capacity()
            + self.last_at.capacity()
            + self.ended_at.as_ref().map_or(0, String::capacity);
        if bytes > MAX_TURN_BYTES {
            self.pending.bytes = MAX_TURN_BYTES + 1;
            self.pending.messages = Vec::new();
            self.replies.clear();
        }
    }

    fn finish(
        mut self,
        next: bool,
        output: &mut FileOutput<'_>,
        cwd: &str,
        send: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        if self.invalid_record {
            return Ok(());
        }
        if self.forget {
            send(json!({"type":"issue","reason":"FORGET_TURN"}))?;
            return Ok(());
        }
        if matches!(self.kind, TurnKind::Synthetic { .. })
            && self.reply_id.is_none()
            && self.pending.bytes <= MAX_TURN_BYTES
        {
            return Ok(());
        }
        let completed = self
            .ended_at
            .as_deref()
            .or(next.then_some(self.last_at.as_str()));
        let end = if completed.is_none() {
            Err("TURN_INCOMPLETE")
        } else {
            completed
                .filter(|_| !self.invalid_time)
                .and_then(|s| timestamp(s, output.input.now).map(|t| (s, t)))
                .ok_or("TIMESTAMP_INVALID")
        };
        if let Some(text) = self.reply_id.and_then(|id| self.replies.remove(&id)) {
            self.pending.push(PendingMessage {
                session: self.reply_session.into(),
                cwd: cwd.into(),
                speaker: "assistant".into(),
                content: text,
                observed: self.reply_at,
                media: 0,
            });
        }
        output.finish_turn(self.pending, end, send)
    }
}

pub(super) fn read(
    input: &Input,
    parser: &mut HistorySession<'_>,
    file: &mut HistoryFile,
    bytes: u64,
    cwd: &str,
    check: &impl Fn() -> Result<()>,
    send: &mut impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let mut turn: Option<Turn> = None;
    let mut output = FileOutput::new(input);
    lines(file, Some(bytes), check, |line, offset| {
        send(json!({"type":"count","name":"records","amount":1}))?;
        let row = project(parser, line)?;
        let Row {
            timestamp,
            mut event,
            ..
        } = match row {
            None
            | Some(Row {
                event: Event::User { prompt: None, .. },
                ..
            }) => {
                // A malformed follow-up can still belong to an open turn.
                if let Some(previous) = turn.take_if(|t| t.ended_at.is_some()) {
                    previous.finish(true, &mut output, cwd, send)?;
                } else if row.is_none()
                    && let Some(open) = &mut turn
                {
                    // A failed projection could have hidden a forget call.
                    open.invalid_record = true;
                }
                send(json!({"type":"issue","reason":"RECORD_INVALID"}))?;
                return Ok(());
            }
            Some(row) => row,
        };
        let start = match &mut event {
            Event::Synthetic { prompt, .. }
                if turn
                    .as_ref()
                    .is_some_and(|open| open.contains_synthetic(prompt.as_deref())) =>
            {
                event = Event::Activity;
                None
            }
            Event::Synthetic {
                prompt,
                uuid,
                command,
                ..
            } => {
                // Synthetic rows can omit or reuse any earlier prompt ID. The
                // row UUID (or its stable file offset) distinguishes equal replies.
                let id = match uuid {
                    Some(uuid) => format!("claude-synthetic-uuid-{uuid}"),
                    None => format!("claude-synthetic-row-{offset}"),
                };
                Some(Turn::new(
                    id,
                    TurnKind::Synthetic {
                        prompt_id: prompt.take(),
                        is_command: command.is_some(),
                    },
                ))
            }
            Event::Ignore => return Ok(()),
            Event::User {
                prompt: Some(id), ..
            } if turn
                .as_ref()
                .is_none_or(|t| t.ended_at.is_some() || t.pending.id != *id) =>
            {
                Some(Turn::new(std::mem::take(id), TurnKind::Human))
            }
            _ => None,
        };
        if let Some(next) = start
            && let Some(previous) = turn.replace(next)
        {
            previous.finish(true, &mut output, cwd, send)?;
        }
        if let Some(turn) = &mut turn {
            turn.accept(event, timestamp, cwd, input.now);
        }
        Ok(())
    })?;
    if let Some(turn) = turn {
        turn.finish(false, &mut output, cwd, send)?;
    }
    Ok(())
}
