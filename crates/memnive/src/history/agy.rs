use super::{
    FileOutput, HistoryParser, HistorySession, Input, ParseError, PendingMessage, PendingTurn,
    ReadMode, Result, fail, fs, io, open_beneath, safe, timestamp,
};
use crate::history::agy_projection::{Body, Event, MAX_MESSAGE_BYTES, Step};
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, path::Path};

#[path = "agy_db.rs"]
mod db;

const _: () = assert!(MAX_MESSAGE_BYTES == super::MAX_TURN_BYTES);
pub(crate) const MAX_CONVERSATION_BYTES: u64 = 16 * 1024 * 1024;

fn transcript(root: &Path, path: &Path, check: &impl Fn() -> Result<()>) -> Result<Vec<u8>> {
    let mut current = root.to_owned();
    for component in path
        .strip_prefix(root)
        .map_err(|_| fail("SOURCE_UNSAFE"))?
        .components()
    {
        current.push(component);
        let stat = fs::symlink_metadata(&current).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                fail("TRANSCRIPT_UNAVAILABLE")
            } else {
                io(&e)
            }
        })?;
        safe(&stat, current != path)?;
    }
    let mut bytes = Vec::new();
    db::bounded(
        open_beneath(root, path)?,
        MAX_CONVERSATION_BYTES,
        "CONVERSATION_TOO_LARGE",
        check,
        |part| bytes.extend_from_slice(part),
    )?;
    Ok(bytes)
}

pub(crate) struct AgyStep {
    pub(crate) step: Step,
    /// Only user rows start a turn.
    pub(crate) turn: Option<String>,
}

impl HistorySession<'_> {
    pub(crate) fn agy_steps(
        &mut self,
        bytes: &[u8],
        check: &impl Fn() -> Result<()>,
    ) -> Result<BTreeMap<u64, AgyStep>> {
        let created = |step: &Step| {
            DateTime::parse_from_rfc3339(step.created_at.as_deref()?)
                .ok()
                .map(|at| at.to_utc())
        };
        let mut steps = BTreeMap::<u64, AgyStep>::new();
        // Keep the first prompt time even when split_off removes its branch.
        // A missing first time must also survive subsequent writes.
        let mut first_prompts = BTreeMap::new();
        for line in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            check()?;
            let mut step = self
                .parse_agy(line)
                .map_err(|error| {
                    fail(match error {
                        ParseError::Parser => "READER_FAILED",
                        ParseError::Record => "RECORD_INVALID",
                    })
                })?
                .ok_or_else(|| fail("RECORD_INVALID"))?;
            // `/rewind` keeps the abandoned rows and reuses their indices. Steps are
            // created in index order, so none at or after this index can be older; the
            // first of them is the oldest.
            let at = created(&step);
            let rewound = at.is_some_and(|at| {
                steps
                    .range(step.index..)
                    .next()
                    .and_then(|(_, existing)| created(&existing.step))
                    .is_some_and(|previous| previous < at)
            });
            if rewound {
                drop(steps.split_off(&step.index));
            } else if let Some(previous) = steps.get(&step.index) {
                step.forget |= previous.step.forget;
            }
            let index = step.index;
            let turn = matches!(step.event, Event::User(_)).then(|| {
                let first = first_prompts.entry(index).or_insert(at);
                match (*first, at) {
                    (Some(original), Some(time)) if original < time => {
                        format!(
                            "{index}@{}",
                            time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
                        )
                    }
                    _ => index.to_string(),
                }
            });
            steps.insert(index, AgyStep { step, turn });
        }
        Ok(steps)
    }
}

fn turns(
    input: &Input,
    conversation: &db::Conversation,
    steps: BTreeMap<u64, AgyStep>,
    check: &impl Fn() -> Result<()>,
    send: &mut impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let mut output = FileOutput::new(input);
    let mut steps = steps.into_values().peekable();
    while let Some(AgyStep { step: start, turn }) = steps.next() {
        check()?;
        let (Some(id), Event::User(content)) = (turn, start.event) else {
            continue;
        };
        let mut turn = PendingTurn::new(id);
        let mut last = start.created_at.unwrap_or_default();
        let mut invalid = timestamp(&last, input.now).is_none();
        let mut forget = start.forget;
        let message = |speaker: &str, content: String, observed: String| PendingMessage {
            session: Cow::Borrowed(conversation.id.as_str()),
            cwd: conversation.directory.clone(),
            speaker: speaker.into(),
            content,
            observed,
            media: 0,
        };
        let mut oversized = matches!(content, Body::TooLarge);
        if let Body::Text(text) = content
            && !text.is_empty()
        {
            turn.push(message("user", text, last.clone()));
        }
        let mut response = None;
        while let Some(AgyStep { step, .. }) = steps.next_if(|s| s.turn.is_none()) {
            check()?;
            last = step.created_at.unwrap_or_default();
            invalid |= timestamp(&last, input.now).is_none();
            forget |= step.forget;
            if let Event::Response(text) = step.event {
                response = Some((text, last.clone()));
            }
        }
        if steps.peek().is_none() || forget {
            let reason = if steps.peek().is_none() {
                "TURN_INCOMPLETE"
            } else {
                "FORGET_TURN"
            };
            send(json!({"type":"issue","reason":reason}))?;
            continue;
        }
        match response {
            Some((Body::Text(text), at)) => turn.push(message("assistant", text, at)),
            Some((Body::TooLarge, _)) => oversized = true,
            None => {}
        }
        if oversized {
            send(json!({"type":"issue","reason":"EVENT_FRAME_TOO_LARGE"}))?;
            continue;
        }
        let completed = timestamp(&last, input.now)
            .filter(|_| !invalid)
            .map(|t| (last.as_str(), t))
            .ok_or("TIMESTAMP_INVALID");
        output.finish_turn(turn, completed, send)?;
    }
    Ok(())
}

pub(in crate::history) fn read(
    input: &Input,
    mode: ReadMode,
    root: &Path,
    check: &impl Fn() -> Result<()>,
    send: &mut impl FnMut(Value) -> Result<()>,
    mut between_reads: impl FnMut(&Path),
) -> Result<()> {
    let conversations = db::conversations(root, check, &mut between_reads)?;
    let parser = HistoryParser::new().map_err(|_| fail("READER_FAILED"))?;
    for conversation in conversations {
        check()?;
        let read = (|| {
            let conversation = conversation?;
            if let ReadMode::Import(selected) = mode
                && !selected(&conversation.directory)?
            {
                return Ok(());
            }
            let path = root
                .join("brain")
                .join(&conversation.id)
                .join(".system_generated/logs/transcript_full.jsonl");
            let first = transcript(root, &path, check)?;
            between_reads(&path);
            let second = transcript(root, &path, check).map_err(|e| {
                if e == "TRANSCRIPT_UNAVAILABLE" {
                    fail("SOURCE_CHANGED")
                } else {
                    e
                }
            })?;
            if first != second {
                return Err(fail("SOURCE_CHANGED"));
            }
            drop(second);
            let steps = parser.session().agy_steps(&first, check)?;
            send(json!({"type":"file","directory":conversation.directory}))?;
            match mode {
                ReadMode::Import(_) => turns(input, &conversation, steps, check, send)?,
                ReadMode::List => {
                    let mut listed = false;
                    turns(input, &conversation, steps, check, &mut |message| {
                        if message["type"] == "event" && !listed {
                            listed = true;
                            let time = message["observedAt"]
                                .as_str()
                                .expect("reader timestamp")
                                .parse()
                                .map_err(|_| fail("TIMESTAMP_INVALID"))?;
                            send(super::session_listing(
                                input,
                                &conversation.directory,
                                time,
                            )?)?;
                        } else if message["type"] == "issue" {
                            send(message)?;
                        }
                        Ok(())
                    })?;
                }
            }
            send(json!({"type":"count","name":"processedFiles","amount":1}))?;
            Ok(())
        })();
        match read {
            Ok(()) => {}
            Err(reason)
                if matches!(
                    reason.as_str(),
                    "CONVERSATION_TOO_LARGE"
                        | "TRANSCRIPT_UNAVAILABLE"
                        | "SOURCE_CHANGED"
                        | "SOURCE_UNSAFE"
                        | "SOURCE_MISSING"
                        | "FILE_INVALID"
                        | "RECORD_INVALID"
                        | "LAUNCH_DIRECTORY_UNKNOWN"
                        | "AFTER_CAPTURE_START"
                        | "TIMESTAMP_INVALID"
                        | "CHILD_TASK"
                ) =>
            {
                send(json!({"type":"issue","reason":reason}))?;
            }
            Err(reason) => return Err(reason),
        }
    }
    send(json!({"type":"done"}))?;
    Ok(())
}
