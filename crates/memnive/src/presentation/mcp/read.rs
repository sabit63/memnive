//! Build Markdown sections from validated Worker read results.
use super::{
    models::{Next, Page, Position, RenderError, Segment},
    quote,
    values::*,
};
use crate::markdown::code;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

pub(crate) const RECOLLECTION_GUIDANCE: &str = "Your memories from earlier conversations.";

pub(crate) fn empty_words_guidance(action: &str) -> Option<&'static str> {
    match action {
        "find" => Some(
            "Whole words only. For a complete identifier with no match, stop unless you have a new lead.",
        ),
        "remembered" => {
            Some("Words match only whole words. If a word was cut short, write it in full.")
        }
        _ => None,
    }
}

pub(crate) fn page(action: &str, value: &Value, words: Option<&str>) -> Page {
    let result_shape = match action {
        "remembered" => "find",
        "recent" if value.get("hits").is_some() => "search",
        other => other,
    };
    let title = match action {
        "search" if value["timeline"] == true => "Policy timeline",
        "search" => "Search results",
        "find" => "Find results",
        "remembered" => "Remembered memories",
        "context" => "Conversation context",
        "recent" if result_shape == "search" => "Recent conversation search results",
        "recent" => "Recent conversations",
        "related" => "Related records",
        "sources" => "Sources",
        _ => "Record",
    };
    let mut heading = format!("# {title}\n\n");
    if matches!(result_shape, "search" | "find" | "related") {
        writeln!(heading, "{RECOLLECTION_GUIDANCE}\n").expect("String write");
    }
    if let Some(known_at) = value["knownAt"].as_str() {
        writeln!(heading, "Known at: {known_at}\n").expect("String write");
    }
    if result_shape == "search" {
        writeln!(
            heading,
            "Candidates: {}\nSemantic search: {}\n",
            value["candidates"],
            text(&value["searchRoute"]["semantic"])
        )
        .expect("String write");
    }
    let supplement = if action == "search" && value["timeline"] != true {
        newer_memories(value["hits"].as_array().expect("validated hits"))
    } else {
        String::new()
    };
    diagnostics(&mut heading, &value["diagnostics"]);
    let shared = shared_metadata(result_shape, value, &mut heading);
    let mut times = Vec::new();
    let segments = match result_shape {
        "search" if value["timeline"] == true => {
            heading.push_str("Each page: oldest first. Later pages: weaker matches. Saved = recorded, validity = applicability. Later need not supersede earlier. Flag conflicts.\n\n");
            let entries = timeline(value, &shared);
            times = entries.iter().map(|(at, _)| *at).collect();
            entries.into_iter().map(|(_, section)| section).collect()
        }
        "search" | "find" | "related" => value["hits"]
            .as_array()
            .expect("validated hits")
            .iter()
            .flat_map(|item| {
                let nearby = extra_turns(item).map(|turn| nearby_turn(turn, item, &shared));
                std::iter::once(hit(item, words, &shared, false)).chain(nearby)
            })
            .collect(),
        "context" => context(&value["context"], &mut heading, &shared),
        "recent" => value["conversations"]
            .as_array()
            .expect("validated conversations")
            .iter()
            .map(conversation)
            .collect(),
        "sources" => value["items"]
            .as_array()
            .expect("validated sources")
            .iter()
            .map(|item| {
                let mut metadata = ref_line(&memory_ref(&item["inputId"]));
                metadata.push_str(&ref_line(&reference(
                    "claim",
                    &item["claimId"],
                    &value["knownAt"],
                )));
                Shared::default().attributes(&mut metadata, &item["attributes"]);
                metadata.push_str(&span(&item["startChar"], &item["endChar"], &item["total"]));
                Segment {
                    heading: "Memory evidence".into(),
                    metadata,
                    body: text(&item["text"]).into(),
                }
            })
            .collect(),
        _ => record(value),
    };
    if segments.is_empty() {
        heading.push_str(if matches!(result_shape, "get" | "context") {
            "No readable record.\n\n"
        } else {
            "No records on this page.\n\n"
        });
    }
    Page {
        supplement,
        heading,
        segments,
        closing: closing(result_shape, value),
        times,
    }
}

// The cursor only pages through the hits already fetched. Past `limit` the
// remaining candidates are reachable only by a new search.
fn closing(shape: &str, value: &Value) -> String {
    let shown = value["hits"].as_array().map_or(0, Vec::len) as u64;
    match value["candidates"].as_u64() {
        Some(candidates) if shape == "search" && candidates > shown => format!(
            "Top {shown} of {candidates} candidates shown. Narrow the query or raise limit.\n"
        ),
        _ => COMPLETE.to_owned(),
    }
}

// Stable across pages but scoped: imported conversation IDs may be reused.
fn show_conversation(output: &mut String, scope: &Value, conversation: &Value) {
    if let (Some(scope), Some(id)) = (scope.as_str(), conversation.as_str()) {
        let digest = Sha256::digest(format!("{scope}/{id}"));
        writeln!(
            output,
            "Conversation: {}",
            crate::encoding::hex(&digest[..8])
        )
        .expect("String write");
    }
}

fn extra_turns(hit: &Value) -> impl Iterator<Item = &Value> {
    hit["neighbours"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|turn| turn["inResults"] != true)
}

fn shared_metadata(shape: &str, page: &Value, heading: &mut String) -> Shared {
    let mut shared = Shared::default();
    let start = heading.len();
    let rows: Vec<_> = match shape {
        "context" => page["context"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| &item["attributes"])
            .collect(),
        "search" | "find" | "related" => {
            let hits = page["hits"].as_array().expect("validated hits");
            let Some(first) = hits.first() else {
                return shared;
            };
            if !hits.iter().all(|hit| hit["record"]["kind"] == "memory") {
                return shared;
            }
            let conversation = &first["record"]["conversationId"];
            if conversation.is_string()
                && hits.iter().all(|hit| {
                    hit["scopeId"] == first["scopeId"]
                        && hit["record"]["conversationId"] == *conversation
                })
            {
                show_conversation(heading, &first["scopeId"], conversation);
                shared.conversation = true;
            }
            hits.iter()
                .flat_map(|hit| {
                    std::iter::once(&hit["record"]["attributes"])
                        .chain(extra_turns(hit).map(|turn| &turn["attributes"]))
                })
                .collect()
        }
        _ => return shared,
    };
    shared.write_header(heading, &page["knownAt"], &rows);
    if heading.len() > start {
        heading.push('\n');
    }
    shared
}

fn newer_memories(hits: &[Value]) -> String {
    let mut rest = hits.iter();
    let Some(claim) = rest.find(|hit| hit["record"]["kind"] == "claim") else {
        return String::new();
    };
    if !claim["scopeId"].is_string() {
        return String::new();
    }
    let Some(latest) = crate::api::timestamp(&claim["at"]) else {
        return String::new();
    };
    let mut output = String::new();
    for hit in rest
        .filter(|hit| {
            hit["record"]["kind"] == "memory"
                && hit["scopeId"] == claim["scopeId"]
                && crate::api::timestamp(&hit["at"]).is_some_and(|at| at > latest)
        })
        .take(3)
    {
        if output.is_empty() {
            output.push_str(
                "Matching Memories newer than the top Claim's latest evidence in this Scope:\n",
            );
        }
        let excerpt = hit.get("excerpt").unwrap_or(&hit["record"]["excerpt"]);
        let mut chars = text(&excerpt["text"]).chars();
        let mut preview = String::new();
        if excerpt["omittedBefore"] == true {
            preview.push('…');
        }
        preview.extend(chars.by_ref().take(96));
        if chars.next().is_some() || excerpt["omittedAfter"] == true {
            preview.push('…');
        }
        write!(
            output,
            "- {} {} ",
            code(&memory_ref(&hit["ref"]["id"])),
            code(text(&hit["at"])),
        )
        .expect("String write");
        if hit["unverified"] == true {
            output.push_str("Match: **unverified** ");
        }
        if let Some(speaker) = hit["record"]["attributes"]["speaker"].as_str() {
            write!(output, "Speaker: {} ", code(speaker)).expect("String write");
        }
        writeln!(output, "{}", code(&preview)).expect("String write");
    }
    if !output.is_empty() {
        output.push('\n');
    }
    output
}

// Entries keep the search rank, so a page that cannot hold them all leaves the
// weakest matches for later pages, not the newest events. Each rendered page
// shows its own entries by time.
fn timeline(page: &Value, shared: &Shared) -> Vec<(Option<i64>, Segment)> {
    let mut entries = Vec::new();
    for item in page["hits"].as_array().expect("validated hits") {
        let mut section = hit(item, None, shared, true);
        let record = &item["record"];
        if let Some(claim) = record.get("claim") {
            field(&mut section.metadata, "Published", &claim["knownFrom"]);
            if let Some(spans) = claim["evidence"].as_array() {
                for span in spans.iter().take(3) {
                    writeln!(
                        section.metadata,
                        "Source: {} [{}, {})",
                        code(&memory_ref(&span["inputId"])),
                        span["startChar"],
                        span["endChar"]
                    )
                    .expect("String write");
                }
                if spans.len() > 3 {
                    section
                        .metadata
                        .push_str("More evidence: use sources with the Claim ref.\n");
                }
            }
        } else if record["kind"] != "memory" {
            field(&mut section.metadata, "Published", &item["at"]);
        }
        entries.push((crate::api::timestamp(&item["at"]), section));
        for turn in extra_turns(item) {
            let attrs = &turn["attributes"];
            let at = attrs.get("occurredAt").unwrap_or(&attrs["savedAt"]);
            entries.push((crate::api::timestamp(at), nearby_turn(turn, item, shared)));
        }
    }
    entries
}

fn nearby_turn(turn: &Value, anchor: &Value, shared: &Shared) -> Segment {
    let mut metadata = ref_line(&memory_ref(&turn["ref"]["id"]));
    if !shared.conversation {
        show_conversation(
            &mut metadata,
            &anchor["scopeId"],
            &anchor["record"]["conversationId"],
        );
    }
    writeln!(
        metadata,
        "After: {}",
        code(&memory_ref(&anchor["ref"]["id"]))
    )
    .expect("String write");
    shared.attributes(&mut metadata, &turn["attributes"]);
    let mut chars = text(&turn["text"]).chars();
    let mut body: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() || turn["truncated"] == true {
        body.push('…');
        metadata.push_str("Truncated. Use get with this ref.\n");
    }
    Segment {
        heading: "Nearby turn (context only)".into(),
        metadata,
        body,
    }
}

fn context(context: &Value, heading: &mut String, shared: &Shared) -> Vec<Segment> {
    show_conversation(heading, &context["scopeId"], &context["conversationId"]);
    if context["moreBefore"] == true {
        heading.push_str("Earlier utterances exist before this window.\n\n");
    }
    if context["moreAfter"] == true {
        heading.push_str("Later utterances exist after this window.\n\n");
    }
    context["items"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, item)| {
            let mut metadata = ref_line(&memory_ref(&item["ref"]["id"]));
            shared.attributes(&mut metadata, &item["attributes"]);
            if item["truncated"] == true {
                metadata.push_str("Truncated. Use get with this ref.\n");
            }
            Segment {
                heading: if context["anchor"] == index {
                    "Memory (anchor)"
                } else {
                    "Memory"
                }
                .into(),
                metadata,
                body: text(&item["text"]).into(),
            }
        })
        .collect()
}

fn conversation(value: &Value) -> Segment {
    let first = &value["first"];
    let last = &value["last"];
    let mut metadata = format!("Period: {}", text(&first["at"]));
    if first["at"] != last["at"] {
        write!(metadata, " to {}", text(&last["at"])).expect("String write");
    }
    writeln!(metadata, "\nUtterances: {}", value["memories"]).expect("String write");
    show_conversation(&mut metadata, &value["scopeId"], &value["conversationId"]);
    if let Some(source) = first["attributes"]["sourceTag"].as_str() {
        writeln!(metadata, "Source: {}", code(source)).expect("String write");
    }
    environment(&mut metadata, value);
    let first_ref = code(&memory_ref(&first["ref"]["id"]));
    let body = if first["ref"] == last["ref"] {
        writeln!(metadata, "First and last ref: {first_ref}").expect("String write");
        excerpt(&first["excerpt"])
    } else {
        let last_ref = code(&memory_ref(&last["ref"]["id"]));
        writeln!(metadata, "First ref: {first_ref}\nLast ref: {last_ref}").expect("String write");
        format!(
            "First: {}\n\nLast: {}",
            excerpt(&first["excerpt"]),
            excerpt(&last["excerpt"])
        )
    };
    Segment {
        heading: "Conversation".into(),
        metadata,
        body,
    }
}

// Only narrow an already omitted side around a unique literal match. The
// Worker's excerpt is authoritative for inflections and ambiguous matches.
fn focused_excerpt(value: &Value, words: &str) -> Option<Value> {
    const FLANK: usize = 320;
    if value["omittedBefore"] != true && value["omittedAfter"] != true {
        return None;
    }
    let body = value["text"].as_str()?;
    let at = body.find(words)?;
    if words.trim().is_empty() || body.rfind(words) != Some(at) {
        return None;
    }
    let (before, after) = (&body[..at], &body[at + words.len()..]);
    let mut start = 0;
    let mut end = body.len();
    if value["omittedBefore"] == true {
        start = before
            .char_indices()
            .rev()
            .nth(FLANK - 1)
            .map_or(0, |(i, _)| i);
    }
    if value["omittedAfter"] == true {
        end = at
            + words.len()
            + after
                .char_indices()
                .nth(FLANK)
                .map_or(after.len(), |(i, _)| i);
    }
    if start == 0 && end == body.len() {
        return None;
    }
    let mut focused = value.clone();
    focused["text"] = body[start..end].into();
    focused["start"] = value["start"]
        .as_u64()?
        .checked_add(body[..start].chars().count() as u64)?
        .into();
    focused["end"] = value["end"]
        .as_u64()?
        .checked_sub(body[end..].chars().count() as u64)?
        .into();
    Some(focused)
}

fn hit(hit: &Value, words: Option<&str>, shared: &Shared, timeline: bool) -> Segment {
    let record = &hit["record"];
    let record_kind = text(&record["kind"]);
    let reference_value = &hit["ref"];
    let mut metadata = ref_line(&reference(
        record_kind,
        &reference_value["id"],
        &reference_value["knownAt"],
    ));
    if record_kind == "claim" {
        field(&mut metadata, "Latest evidence", &hit["at"]);
    }
    if !shared.conversation {
        show_conversation(&mut metadata, &hit["scopeId"], &record["conversationId"]);
    }
    if let Some(window) = hit.get("neighbours") {
        if window["laterTurns"] == 0 && window["moreAfter"] == false {
            metadata.push_str("No later turn in this conversation at this snapshot.\n");
        }
        for turn in window["items"].as_array().into_iter().flatten() {
            if turn["inResults"] == true {
                writeln!(
                    metadata,
                    "Later user turn in results: {}",
                    code(&memory_ref(&turn["ref"]["id"]))
                )
                .expect("String write");
            }
        }
        if window["moreAfter"] == true {
            metadata
                .push_str("Later turns exist beyond this window. Check context for corrections.\n");
        }
    }
    environment(
        &mut metadata,
        record
            .get("claim")
            .or_else(|| record.get("entity"))
            .unwrap_or(record),
    );
    let body = if let Some(value) = hit.get("excerpt").or_else(|| record.get("excerpt")) {
        if record_kind == "memory" {
            shared.attributes(&mut metadata, &record["attributes"]);
        }
        field(&mut metadata, "Position", &record["position"]);
        field(&mut metadata, "Category", &record["category"]);
        let focused = words
            .filter(|_| record_kind == "memory")
            .and_then(|words| focused_excerpt(value, words));
        let value = focused.as_ref().unwrap_or(value);
        if value["omittedBefore"] == true || value["omittedAfter"] == true {
            metadata.push_str(&excerpt_range(value));
        }
        excerpt(value)
    } else {
        match record_kind {
            "claim" => {
                let claim = &record["claim"];
                claim_times(&mut metadata, claim, false);
                // A timeline lists the sources themselves.
                if !timeline {
                    evidence_count(&mut metadata, claim);
                }
                text(&claim["text"]).into()
            }
            "topic" => {
                field(&mut metadata, "Category", &record["category"]);
                let mut title = text(&record["title"]).to_owned();
                if let Some(claims) = record["claims"]
                    .as_array()
                    .filter(|claims| !claims.is_empty())
                {
                    title.push_str("\n\nClaims:");
                    for claim in claims {
                        let claim = reference("claim", claim, &reference_value["knownAt"]);
                        write!(title, "\n- {claim}").expect("String write");
                    }
                }
                title
            }
            "entity" => entity_text(&record["entity"]["name"], record),
            _ => String::new(),
        }
    };
    if hit["unverified"] == true {
        metadata.push_str("Match: **unverified**\n");
    }
    Segment {
        heading: kind(record_kind).into(),
        metadata,
        body,
    }
}

fn record(value: &Value) -> Vec<Segment> {
    let record = &value["record"];
    let reference_value = &value["ref"];
    let known_at = &value["knownAt"];
    let record_kind = text(&record["kind"]);
    if record.is_null() {
        return Vec::new();
    }
    let mut metadata = ref_line(&reference(record_kind, &reference_value["id"], known_at));
    environment(&mut metadata, record);
    let body = match record_kind {
        "memory" => {
            Shared::default().attributes(&mut metadata, &record["attributes"]);
            if let Some(range) = record.get("bodyRange") {
                metadata.push_str(&span(&range["start"], &range["end"], &range["total"]));
            }
            text(&record["body"]).to_owned()
        }
        "claim" => {
            claim_times(&mut metadata, record, true);
            evidence_count(&mut metadata, record);
            text(&record["text"]).into()
        }
        "topic" => {
            field(&mut metadata, "Category", &record["category"]);
            text(&record["title"]).into()
        }
        "entity" => entity_text(&record["name"], record),
        _ => String::new(),
    };
    let mut segments = vec![Segment {
        heading: kind(record_kind).into(),
        metadata,
        body,
    }];
    for claim in record["claims"].as_array().into_iter().flatten() {
        let mut metadata = ref_line(&reference("claim", &claim["claimId"], known_at));
        if let Some(target) = claim["isTarget"].as_bool() {
            metadata.push_str(if target {
                "Entity role: applicability target\n"
            } else {
                "Entity role: mentioned\n"
            });
        }
        segments.push(Segment {
            heading: "Claim".into(),
            metadata,
            body: text(&claim["text"]).into(),
        });
    }
    segments
}

fn field(output: &mut String, label: &str, value: &Value) {
    if let Some(value) = value.as_str() {
        writeln!(output, "{label}: {}", code(value)).expect("String write");
    }
}

// `unknown_validity` shows a validity with no known bound. A search hit leaves
// that line out. It says nothing and repeats on every Claim.
fn claim_times(output: &mut String, claim: &Value, unknown_validity: bool) {
    field(output, "Position", &claim["position"]);
    // A time bound may contain a model-generated absolute value. Bound its
    // display length so record metadata leaves room for text on small pages.
    let display_bound = |value: &Value| {
        let value = bound(value);
        if value.chars().count() > 64 {
            format!("{}…", value.chars().take(64).collect::<String>())
        } else {
            value
        }
    };
    let from = display_bound(&claim["validFrom"]);
    let to = display_bound(&claim["validTo"]);
    if unknown_validity || from != "unknown" || to != "unknown" {
        writeln!(output, "Validity: [{from}, {to})").expect("String write");
    }
    if let Some(occurred) = claim.get("occurred") {
        let from = display_bound(&occurred["from"]);
        let to = display_bound(&occurred["to"]);
        writeln!(output, "Occurrence: [{from}, {to})").expect("String write");
    }
}

fn evidence_count(output: &mut String, claim: &Value) {
    if let Some(evidence) = claim["evidence"].as_array() {
        writeln!(output, "Evidence spans: {}", evidence.len()).expect("String write");
    }
}

fn entity_text(name: &Value, entity: &Value) -> String {
    let mut output = text(name).to_owned();
    for (label, value) in [
        ("Description", &entity["description"]),
        ("Shared profile name", &entity["profile"]["name"]),
        (
            "Shared profile description",
            &entity["profile"]["description"],
        ),
    ] {
        if let Some(value) = value.as_str() {
            write!(output, "\n\n{label}: {value}").expect("String write");
        }
    }
    if let Some(members) = entity["profile"]["members"].as_array() {
        write!(output, "\n\nShared profile members: {}", members.len()).expect("String write");
    }
    output
}

const COMPLETE: &str = "Complete. No further content.\n";

impl Page {
    pub(crate) fn render(
        &self,
        position: Position,
        budget: usize,
        worker_next: bool,
        mut continuation: impl FnMut(Next) -> String,
    ) -> Result<(String, Option<Next>), RenderError> {
        // Prioritize a complete first hit over the optional supplement.
        if position == Position::start(1)
            && !self.supplement.is_empty()
            && let Some(remaining) = budget.checked_sub(self.supplement.chars().count())
            && let Ok((mut output, next)) =
                self.render_sections(position, remaining, worker_next, &mut continuation)
            && !matches!(next, Some(Next::Here(Position { item: 0, .. })))
        {
            output.insert_str(self.heading.len(), &self.supplement);
            return Ok((output, next));
        }
        self.render_sections(position, budget, worker_next, continuation)
    }

    fn render_sections(
        &self,
        mut position: Position,
        budget: usize,
        worker_next: bool,
        mut continuation: impl FnMut(Next) -> String,
    ) -> Result<(String, Option<Next>), RenderError> {
        if position.item > self.segments.len()
            || (position.item == self.segments.len()
                && (position.offset != 0 || position.item != 0))
            || position.item >= position.number
        {
            return Err(RenderError::InvalidPosition);
        }
        let mut output = self.heading.clone();
        let mut used = output.chars().count();
        let suffix = |position: Position, continuation: &mut dyn FnMut(Next) -> String| {
            let next = if position.item < self.segments.len() {
                Some(Next::Here(position))
            } else if worker_next {
                Some(Next::Worker(Position::start(position.number)))
            } else {
                None
            };
            let text = next.map_or_else(|| self.closing.clone(), continuation);
            (text, next)
        };
        let mut previous = None;
        let first = position.number;
        let mut whole = Vec::new();
        while let Some(segment) = self.segments.get(position.item) {
            let mut boundaries: Vec<_> =
                segment.body.char_indices().map(|(byte, _)| byte).collect();
            boundaries.push(segment.body.len());
            let total = boundaries.len() - 1;
            if position.offset > 0 && position.offset >= total {
                return Err(RenderError::InvalidPosition);
            }
            let heading = section_heading(position.number, segment, position.offset > 0);
            let fixed = used + heading.chars().count() + 1;
            let body = &segment.body[boundaries[position.offset]..];
            let after = Position {
                item: position.item + 1,
                number: position.number + 1,
                offset: 0,
            };
            let (tail, next) = suffix(after, &mut continuation);
            let full = quote(body);
            let needed = fixed + full.chars().count() + tail.chars().count();
            if needed <= budget {
                used += heading.chars().count() + full.chars().count() + 1;
                whole.push((position.item, position.offset > 0, full));
                previous = Some((tail, next));
                position = after;
                continue;
            }
            if let Some((tail, next)) = previous {
                self.write_sections(&mut output, first, whole);
                output.push_str(&tail);
                return Ok((output, next));
            }
            let mut low = position.offset + 1;
            let mut high = total.saturating_sub(1);
            let mut best = None;
            let mut required = needed;
            while low <= high {
                let mut end = low + (high - low) / 2;
                let split_crlf = |end: usize| {
                    let byte = boundaries[end];
                    byte > 0 && segment.body.as_bytes().get(byte - 1..=byte) == Some(b"\r\n")
                };
                if split_crlf(end) {
                    end += 1;
                }
                if end == total {
                    if end <= low {
                        break;
                    }
                    high = end - 2;
                    continue;
                }
                let chunk = quote(&segment.body[boundaries[position.offset]..boundaries[end]]);
                let next = Next::Here(Position {
                    offset: end,
                    ..position
                });
                let tail = continuation(next);
                let length = fixed + chunk.chars().count() + tail.chars().count();
                required = required.min(length);
                if length <= budget {
                    best = Some((chunk, tail, next));
                    low = end + 1;
                } else {
                    high = if split_crlf(end - 1) && end - 1 > position.offset {
                        end - 2
                    } else {
                        end - 1
                    };
                }
            }
            let Some((chunk, tail, next)) = best else {
                return Err(RenderError::Budget { required });
            };
            output.push_str(&heading);
            output.push_str(&chunk);
            output.push('\n');
            output.push_str(&tail);
            return Ok((output, Some(next)));
        }
        let (tail, next) = previous.unwrap_or_else(|| suffix(position, &mut continuation));
        let required = used + tail.chars().count();
        if required > budget {
            return Err(RenderError::Budget { required });
        }
        self.write_sections(&mut output, first, whole);
        output.push_str(&tail);
        Ok((output, next))
    }

    // Numbers follow the shown order. They are the same numbers in any order, so
    // the length measured while filling the page still holds.
    fn write_sections(
        &self,
        output: &mut String,
        first: usize,
        mut whole: Vec<(usize, bool, String)>,
    ) {
        if !self.times.is_empty() {
            // The rest of a section cut on the previous page stays first.
            whole.sort_by_key(|(item, continued, _)| (!continued, self.times[*item]));
        }
        for (index, (item, continued, body)) in whole.into_iter().enumerate() {
            output.push_str(&section_heading(
                first + index,
                &self.segments[item],
                continued,
            ));
            output.push_str(&body);
            output.push('\n');
        }
    }
}

fn section_heading(number: usize, segment: &Segment, continued: bool) -> String {
    format!(
        "## {number}. {}{}\n\n{}\n",
        segment.heading,
        if continued { " (continued)" } else { "" },
        segment.metadata,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_memories_preserve_match_speaker_and_omissions() {
        use serde_json::json;
        let summary = newer_memories(&[
            json!({"scopeId":"work","at":"2026-01-01T00:00:00Z","record":{"kind":"claim"}}),
            json!({"scopeId":"work","at":"2026-01-02T00:00:00Z","ref":{"id":"a"},
                "record":{"kind":"memory","attributes":{"speaker":"assistant"}},
                "unverified":true,"excerpt":{"text":"middle","omittedBefore":true,"omittedAfter":true}}),
        ]);
        assert!(
            summary.contains("Match: **unverified** Speaker: `assistant` `…middle…`"),
            "{summary}"
        );
    }

    #[test]
    fn newer_memories_keep_rank_and_fit_only_on_the_first_page() {
        use serde_json::json;
        let mut hits = vec![json!({"scopeId":"work","at":"2026-01-01T00:00:00Z",
            "ref":{"id":"c","knownAt":"2026-01-04T00:00:00Z"},
            "record":{"kind":"claim","claim":{"text":"Earlier policy"}}})];
        for day in [3, 2, 5, 4] {
            hits.push(
                json!({"scopeId":"work","at":format!("2026-01-0{day}T00:00:00Z"),
                "ref":{"id":day.to_string()},"record":{"kind":"memory",
                "excerpt":{"text":format!("Update {day} {}", "星".repeat(150))}}}),
            );
        }
        let page = page("search", &json!({"hits":hits}), None);
        let summary = &page.supplement;
        assert_eq!(summary.matches("Update").count(), 3);
        assert!(summary.contains("`m_3` `2026-01-03T00:00:00Z` `Update 3"));
        assert!(summary.find("Update 3").unwrap() < summary.find("Update 2").unwrap());
        assert!(summary.contains("Update 5") && !summary.contains("Update 4"));
        assert_eq!(summary.matches('…').count(), 3);
        let render = |position, budget| page.render(position, budget, false, |_| "Continue".into());
        let start = Position::start(1);
        let Err(RenderError::Budget { required }) = render(start, 1) else {
            panic!()
        };
        let (small, _) = render(start, required).unwrap();
        assert!(small.chars().count() <= required && !small.contains(summary));
        let budget = required + summary.chars().count();
        let (tight, _) = render(start, budget).unwrap();
        assert!(!tight.contains(summary));
        assert!(tight.contains("Earlier policy"));
        let budget = budget + 100;
        let (first, next) = render(start, budget).unwrap();
        assert!(first.chars().count() <= budget && first.contains(summary));
        let Some(Next::Here(position)) = next else {
            panic!()
        };
        let (rest, _) = render(position, 4000).unwrap();
        assert!(!rest.contains(summary));
        assert!(rest.contains("Update 4"));
    }

    #[test]
    fn search_distinguishes_latest_evidence_from_publication() {
        use serde_json::json;
        let at = "2026-01-02T00:00:00Z";
        let claim = json!({"scopeId":"work","at":at, "ref":{"id":"c","knownAt":"2026-01-04T00:00:00Z"}, "record":{"kind":"claim",
            "claim":{"text":"Earlier policy","knownFrom":"2026-01-03T00:00:00Z"}}});
        let memory = json!({"scopeId":"work","at":"2026-01-02T00:00:01Z", "ref":{"id":"m"},
            "record":{"kind":"memory"}, "excerpt":{"text":"Correction"}});
        let render = |hits: Value, timeline: bool| {
            page("search", &json!({"hits":hits, "timeline":timeline}), None)
                .render(Position::start(1), 4000, false, |_| "More".into())
                .unwrap()
                .0
        };
        let hits = json!([claim, memory]);
        let normal = render(hits.clone(), false);
        let timeline = render(hits, true);
        for output in [&normal, &timeline] {
            assert_eq!(output.matches("Latest evidence:").count(), 1);
            assert!(output.contains("Latest evidence: `2026-01-02T00:00:00Z`"));
        }
        assert!(!normal.contains("Published:"));
        assert_eq!(timeline.matches("Published:").count(), 1);
        assert_eq!(normal.matches("Matching Memories newer").count(), 1);
        assert!(!timeline.contains("Matching Memories newer"));

        let topic = json!({"scopeId":"work","ref":{"id":"t","knownAt":at},"record":{"kind":"topic","title":"Policy"}});
        assert!(render(json!([topic, claim, memory]), false).contains("Matching Memories newer"));
        let mut newer_claim = claim.clone();
        newer_claim["at"] = json!("2026-01-02T00:00:02Z");
        assert!(
            render(json!([claim, newer_claim, memory]), false).contains("Matching Memories newer")
        );
        let mut equal = memory.clone();
        equal["at"] = json!("2026-01-02T09:00:00+09:00");
        let mut other = memory.clone();
        other["scopeId"] = json!("other");
        for hits in [
            json!([claim, other]),
            json!([memory, claim]),
            json!([memory, claim, newer_claim]),
            json!([newer_claim, memory, claim]),
            json!([claim, equal]),
            json!([claim]),
            json!([memory]),
        ] {
            assert!(!render(hits, false).contains("Matching Memories newer"));
        }
    }

    #[test]
    fn shared_fields_survive_continuations_without_repeating_per_turn() {
        let at = "2026-01-02T00:00:00.123Z";
        let turn = |id: &str, time: &str| {
            serde_json::json!({
                "ref":{"id":id}, "text":"旅".repeat(800), "attributes":{
                    "speaker":"user", "savedAt":at, "occurredAt":time,
                    "environment":{"name":"Tablet","os":"Linux"}
                }
            })
        };
        let data = serde_json::json!({"knownAt":at, "context":{
            "anchor":0,"items":[turn("a","2026-01-01T09:20:31.000Z"),
                               turn("b","2026-01-01T09:20:31.456Z")]
        }});
        let page = page("context", &data, None);
        let mut position = Position::start(1);
        let mut seen = String::new();
        loop {
            let (output, next) = page
                .render(position, 1000, false, |_| "More\n".into())
                .unwrap();
            assert!(output.chars().count() <= 1000);
            assert_eq!(output.matches("Saved: same as Known at").count(), 1);
            assert_eq!(output.matches("Environment: `Tablet`").count(), 1);
            assert!(output.contains("Observed date: 2026-01-01 UTC"));
            assert!(output.contains("Speaker: `user`"));
            seen.push_str(&output);
            let Some(Next::Here(next)) = next else { break };
            position = next;
        }
        assert!(seen.contains("Observed: 09:20:31\n"));
        assert!(seen.contains("Observed: 09:20:31.456\n"));
        assert_eq!(seen.matches("旅").count(), 1600);
    }

    #[test]
    fn mixed_scope_and_nearby_metadata_stays_with_its_own_turn() {
        let a = "2026-01-01T00:00:00.000Z";
        let b = "2026-01-02T00:00:00.000Z";
        let item = |scope: &str| {
            serde_json::json!({
                "ref":{"id":scope},"scopeId":scope,
                "record":{"kind":"memory","conversationId":"same","excerpt":{"text":"plan"},
                    "attributes":{"savedAt":a,"occurredAt":a,"environment":{"name":"One","os":"Linux"}}}
            })
        };
        let mut first = item("a");
        first["neighbours"] = serde_json::json!({"items":[
            {"ref":{"id":"reply"},"text":"later","attributes":{"savedAt":b,"occurredAt":b}}
        ]});
        let data = serde_json::json!({"knownAt":b,"hits":[first,item("b")]});
        let result = page("search", &data, None);
        for label in ["Conversation:", "Environment:", "Saved:", "Observed date:"] {
            assert!(!result.heading.contains(label));
        }
        assert_eq!(result.segments.len(), 3);
        let reply = &result.segments[1].metadata;
        assert!(reply.contains(&format!("Observed: {b}")));
        assert!(reply.contains(&format!("Saved: {b}")));
        assert!(!reply.contains("Environment:"));
        assert!(result.segments[0].metadata.contains("Environment: `One`"));
        let label = |index: usize| {
            result.segments[index]
                .metadata
                .lines()
                .find(|line| line.starts_with("Conversation: "))
                .unwrap()
        };
        assert_eq!(label(0), label(1));
        assert_ne!(label(0), label(2));
    }

    #[test]
    fn recent_conversation_shows_source_tag_only_when_present() {
        let mut first = serde_json::json!({
            "at":"2026-01-01T00:00:00.000Z",
            "attributes":{},
            "excerpt":{"text":"hello"},
            "ref":{"id":"01900000-0000-4000-8000-000000000001"}
        });
        let make_conversation = |first: &serde_json::Value| {
            conversation(&serde_json::json!({
                "memories":1,
                "first":first,
                "last":first
            }))
        };

        first["attributes"]["sourceTag"] = serde_json::json!("claude-code");
        assert!(
            make_conversation(&first)
                .metadata
                .contains("Source: `claude-code`\n")
        );

        first["attributes"]
            .as_object_mut()
            .unwrap()
            .remove("sourceTag");
        assert!(!make_conversation(&first).metadata.contains("Source:"));
    }

    #[test]
    fn sources_show_total_length_for_full_and_partial_evidence() {
        let value = serde_json::json!({
            "knownAt":"2026-01-01T00:00:00.000Z",
            "items":[
                {"inputId":"01900000-0000-4000-8000-000000000001","claimId":"01900000-0000-4000-8000-000000000002",
                 "startChar":0,"endChar":11,"total":11,"text":"星🙂 evidence","attributes":{}},
                {"inputId":"01900000-0000-4000-8000-000000000003","claimId":"01900000-0000-4000-8000-000000000002",
                 "startChar":20,"endChar":32,"total":100,"text":"partial text","attributes":{}}
            ]
        });
        let (markdown, _) = page("sources", &value, None)
            .render(Position::start(1), 32_000, false, |_| "Continue\n".into())
            .unwrap();
        assert!(markdown.contains("Characters: [0, 11) of 11"), "{markdown}");
        assert!(
            markdown.contains("Characters: [20, 32) of 100"),
            "{markdown}"
        );
    }

    #[test]
    fn memory_get_marks_only_foreign_devices() {
        let mut value = serde_json::json!({"ref":{"id":"01900000-0000-4000-8000-000000000001"},
            "record":{"kind":"memory","attributes":{},"body":"note"}});
        assert!(!record(&value)[0].metadata.contains("Environment:"));
        value["record"]["attributes"]["environment"] =
            serde_json::json!({"name":"My laptop","os":"Linux"});
        assert!(
            record(&value)[0]
                .metadata
                .contains("Environment: `My laptop` (`Linux`)\n")
        );
    }

    #[test]
    fn recollection_guidance_only_appears_on_search_find_and_related_pages() {
        let value = serde_json::json!({
            "knownAt":"2026-01-01T00:00:00.000Z",
            "candidates":0,
            "searchRoute":{"semantic":"disabled"},
            "diagnostics":[],
            "hits":[],
            "items":[],
            "record":null
        });

        for (action, title) in [
            ("search", "Search results"),
            ("find", "Find results"),
            ("related", "Related records"),
        ] {
            let page = page(action, &value, None);
            let (text, _) = page
                .render(Position::start(1), 1000, false, |_| "Continue\n".into())
                .unwrap();
            assert!(
                text.starts_with(&format!(
                    "# {title}\n\n{RECOLLECTION_GUIDANCE}\n\nKnown at:"
                )),
                "{text}"
            );
        }

        for action in ["get", "sources"] {
            let page = page(action, &value, None);
            let (text, _) = page
                .render(Position::start(1), 1000, false, |_| "Continue\n".into())
                .unwrap();
            assert!(!text.contains(RECOLLECTION_GUIDANCE), "{text}");
        }
    }

    #[test]
    fn search_distinguishes_an_empty_window_from_a_limited_one_and_links_existing_hits() {
        let mut result = serde_json::json!({
            "ref":{"id":"01900000-0000-4000-8000-000000000001"},
            "record":{"kind":"memory","attributes":{"speaker":"assistant","savedAt":"2025-01-01T00:00:00Z"},
                "excerpt":{"text":"提案"}},
            "neighbours":{"items":[],"laterTurns":0,"moreAfter":false}
        });
        let empty = hit(&result, None, &Shared::default(), false);
        assert!(
            empty
                .metadata
                .contains("No later turn in this conversation")
        );
        result["neighbours"] = serde_json::json!({
            "laterTurns":4, "moreAfter":true, "items":[
                {"inResults":true,"ref":{"id":"01900000-0000-4000-8000-000000000002"}}]
        });
        let data = serde_json::json!({"hits":[result]});
        let page = page("search", &data, None);
        assert_eq!(page.segments.len(), 1);
        let metadata = &page.segments[0].metadata;
        assert!(
            metadata.contains("Later user turn in results: `m_01900000000040008000000000000002`")
        );
        assert!(metadata.contains("beyond this window"));
        assert!(!metadata.contains("No later turn"));
    }

    #[test]
    fn only_narrow_omitted_sides_of_a_unique_literal_match() {
        let body = format!("{}ORBIT{}", "星".repeat(400), "🌱".repeat(500));
        let mut excerpt = serde_json::json!({
            "text":body, "start":20, "end":925, "total":1000,
            "omittedBefore":true, "omittedAfter":true
        });
        let focused = focused_excerpt(&excerpt, "ORBIT").unwrap();
        assert_eq!(focused["start"], 100);
        assert_eq!(focused["end"], 745);
        assert_eq!(excerpt_range(&focused), "Characters: [100, 745) of 1000\n");
        assert_eq!(
            focused["text"],
            format!("{}ORBIT{}", "星".repeat(320), "🌱".repeat(320))
        );
        for words in ["星", "orbit", "missing", ""] {
            assert!(focused_excerpt(&excerpt, words).is_none());
        }
        excerpt["omittedAfter"] = false.into();
        excerpt["total"] = 925.into();
        assert_eq!(focused_excerpt(&excerpt, "ORBIT").unwrap()["end"], 925);
        excerpt["omittedBefore"] = false.into();
        assert!(focused_excerpt(&excerpt, "ORBIT").is_none());
    }

    #[test]
    fn find_keeps_a_reference_and_marks_only_the_omitted_side() {
        let value = serde_json::json!({"hits":[{
            "ref":{"id":"01900000-0000-4000-8000-000000000001"},
            "record":{"kind":"memory","attributes":{"savedAt":"2025-01-01T00:00:00Z"}},
            "excerpt":{"text":format!("{}ORBIT=17", "星".repeat(500)), "start":20, "end":528,
                "total":528,"omittedBefore":true,"omittedAfter":false}
        }]});
        for action in ["find", "remembered"] {
            let (markdown, next) = page(action, &value, Some("ORBIT"))
                .render(Position::start(1), 1000, false, |_| {
                    panic!("fits on one page")
                })
                .unwrap();
            assert!(next.is_none());
            assert!(markdown.contains("Ref: `m_01900000000040008000000000000001`"));
            assert!(markdown.contains("Characters: [200, 528) of 528"));
            assert!(
                markdown.contains(&format!("> …\n> {}ORBIT=17\n\nComplete.", "星".repeat(320)))
            );
        }
    }

    #[test]
    fn remembered_and_recent_search_use_distinct_headings_and_keep_the_result_body() {
        let hit = serde_json::json!({
            "record":{"kind":"memory","attributes":{"savedAt":"2025-12-31T00:00:00.000Z"}},
            "ref":{"id":"01900000-0000-4000-8000-000000000001"},
            "excerpt":{"text":"the remembered detail", "start":0, "end":21, "total":21}
        });
        let remembered = serde_json::json!({"hits":[hit], "knownAt":"2026-01-01T00:00:00.000Z"});
        let recent = serde_json::json!({
            "hits":[hit], "knownAt":"2026-01-01T00:00:00.000Z", "candidates":1,
            "searchRoute":{"lexical":true,"semantic":"unavailable"},
            "diagnostics":[{"code":"SEMANTIC_UNAVAILABLE"}]
        });
        for (action, title, shape, value) in [
            ("remembered", "# Remembered memories", "find", remembered),
            (
                "recent",
                "# Recent conversation search results",
                "search",
                recent,
            ),
        ] {
            let render = |action| {
                page(action, &value, None)
                    .render(Position::start(1), 1000, false, |_| {
                        panic!("entire page fits")
                    })
                    .unwrap()
                    .0
            };
            let actual = render(action);
            assert!(!actual.contains("Characters:"));
            assert!(actual.contains("the remembered detail"));
            assert!(actual.contains("Ref: `m_01900000000040008000000000000001`"));
            let (heading, body) = actual.split_once('\n').unwrap();
            assert_eq!(heading, title);
            assert_eq!(body, render(shape).split_once('\n').unwrap().1);
        }
    }

    #[test]
    fn find_pages_name_only_the_missing_knowledge_kinds() {
        let value = serde_json::json!({
            "hits":[],
            "knownAt":"2026-01-01T00:00:00.000Z",
            "diagnostics":[{"code":"KNOWLEDGE_EMPTY","values":{"kinds":["topic","entity"]}}]
        });
        for action in ["find", "remembered", "related"] {
            let (markdown, _) = page(action, &value, None)
                .render(Position::start(1), 1000, false, |_| {
                    panic!("empty page fits")
                })
                .unwrap();
            assert!(
                markdown.contains("Diagnostic: The readable Scopes have no Topics or Entities yet. Memnive builds this knowledge later from Memories saved with `memory_write remember`."),
                "{action}: {markdown}"
            );
        }
    }

    #[test]
    fn search_minimum_budget_includes_recollection_guidance() {
        let value = serde_json::json!({
            "knownAt":"2026-01-01T00:00:00.000Z",
            "candidates":0,
            "searchRoute":{"semantic":"disabled"},
            "diagnostics":[],
            "hits":[]
        });
        let page = page("search", &value, None);
        let Err(RenderError::Budget { required }) =
            page.render(Position::start(1), 1, false, |_| "Continue\n".into())
        else {
            panic!("the short budget must report the required size")
        };
        let (text, _) = page
            .render(Position::start(1), required, false, |_| "Continue\n".into())
            .unwrap();
        assert_eq!(text.chars().count(), required);
        assert!(text.contains(RECOLLECTION_GUIDANCE));
    }

    #[test]
    fn pages_use_unicode_scalar_positions_and_keep_crlf_intact() {
        let line = "🙂🗺星".repeat(420);
        let body = format!("{line}\r\n{line}");
        let page = Page {
            supplement: String::new(),
            heading: "# Record\n\n".into(),
            segments: vec![Segment {
                heading: "Memory".into(),
                metadata: String::new(),
                body,
            }],
            closing: COMPLETE.into(),
            times: Vec::new(),
        };
        let mut position = Position::start(1);
        let mut shown = String::new();
        loop {
            let budget = if position.offset == 0 { 1000 } else { 1100 };
            let (text, next) = page
                .render(position, budget, false, |_| "Continue\n".into())
                .unwrap();
            assert!(text.chars().count() <= budget);
            shown.extend(text.lines().filter_map(|line| line.strip_prefix("> ")));
            let Some(Next::Here(next)) = next else { break };
            assert!(next.offset > position.offset);
            assert_ne!(next.offset, 1261, "split a CRLF");
            position = next;
        }
        assert_eq!(shown, line.repeat(2));
    }

    #[test]
    fn search_renders_excerpt_ranges_conditions_and_diagnostics_without_scores() {
        let value = serde_json::json!({
            "knownAt":"2026-01-01T00:00:00.000Z",
            "candidates":25,
            "searchRoute":{"lexical":true,"semantic":"unavailable"},
            "diagnostics":[{"code":"SEMANTIC_UNAVAILABLE","values":{}}],
            "hits":[{
                "ref":{"kind":"memory","id":"01900000-0000-4000-8000-000000000001"},
                "record":{"kind":"memory","attributes":{"savedAt":"2026-01-01T00:00:00.000Z"},
                "excerpt":{"text":"middle","start":4,"end":10,"total":22,"omittedBefore":true,"omittedAfter":true}},
                "unverified":true,"lexical":0.24,"similarity":0.76
            }]
        });
        let (text, next) = page("search", &value, None)
            .render(Position::start(1), 1000, false, |_| {
                panic!("entire page fits")
            })
            .unwrap();
        assert!(next.is_none());
        for expected in [
            "# Search results",
            "Known at: 2026-01-01",
            "Candidates: 25",
            "Semantic search: unavailable",
            "Diagnostic: Semantic search is unavailable.",
            "Ref: `m_01900000000040008000000000000001`",
            "Match: **unverified**",
            "Characters: [4, 10) of 22",
            "> …\n> middle\n> …",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        for hidden in ["0.24", "0.76", "01900000-0000-4000"] {
            assert!(!text.contains(hidden), "{text}");
        }
    }

    fn timeline_claim(id: &str, day: u8, text: &str) -> Value {
        serde_json::json!({"at":format!("2026-01-{day:02}T00:00:00Z"),
            "ref":{"id":id, "knownAt":"2026-02-01T00:00:00Z"},
            "record":{"kind":"claim", "claim":{"text":text}}})
    }

    // Claim texts of each rendered page, in the order shown.
    fn shown(output: &str) -> Vec<&str> {
        output
            .lines()
            .filter_map(|line| line.strip_prefix("> "))
            .collect()
    }

    fn numbers(output: &str) -> Vec<&str> {
        output
            .lines()
            .filter_map(|line| line.strip_prefix("## "))
            .collect()
    }

    #[test]
    fn timeline_pages_keep_the_best_matches_and_show_each_page_oldest_first() {
        // Search rank: the newest correction first, older and weaker matches after it.
        let value = serde_json::json!({"timeline":true, "hits":[
            timeline_claim("a", 5, "correction"),
            timeline_claim("b", 1, "decision"),
            timeline_claim("c", 3, "weak"),
            timeline_claim("d", 2, "weaker"),
        ]});
        let page = page("search", &value, None);
        let render = |position, budget| page.render(position, budget, false, |_| "More\n".into());

        let (whole, next) = render(Position::start(1), 4000).unwrap();
        assert_eq!(shown(&whole), ["decision", "weaker", "weak", "correction"]);
        assert_eq!(next, None);

        let (first, next) = (1..4000)
            .filter_map(|budget| render(Position::start(1), budget).ok())
            .find(|(output, _)| shown(output).len() == 2)
            .expect("a budget that holds two Claims");
        assert_eq!(shown(&first), ["decision", "correction"]);
        assert_eq!(numbers(&first), ["1. Claim", "2. Claim"]);
        let Some(Next::Here(position)) = next else {
            panic!("the weaker matches remain");
        };

        // The continuation may use another budget.
        let (rest, next) = render(position, 4000).unwrap();
        assert_eq!(shown(&rest), ["weaker", "weak"]);
        assert_eq!(numbers(&rest), ["3. Claim", "4. Claim"]);
        assert_eq!(next, None);
    }

    #[test]
    fn timeline_section_cut_on_the_previous_page_stays_first() {
        let long = "long ".repeat(200);
        let value = serde_json::json!({"timeline":true, "hits":[
            timeline_claim("a", 5, &long),
            timeline_claim("b", 1, "older"),
            timeline_claim("c", 2, "old"),
        ]});
        let page = page("search", &value, None);
        let render = |position, budget| page.render(position, budget, false, |_| "More\n".into());

        let (first, next) = render(Position::start(1), 600).unwrap();
        assert_eq!(numbers(&first), ["1. Claim"]);
        let Some(Next::Here(position)) = next else {
            panic!("the long Claim continues");
        };
        assert!(position.offset > 0);

        let (rest, next) = render(position, 4000).unwrap();
        assert_eq!(
            numbers(&rest),
            ["1. Claim (continued)", "2. Claim", "3. Claim"]
        );
        assert_eq!(shown(&rest)[1..], ["older", "old"]);
        assert_eq!(next, None);
    }

    #[test]
    fn search_hits_leave_out_an_unknown_validity_and_timelines_the_evidence_count() {
        use serde_json::json;
        let unknown = json!({"kind":"unknown"});
        let claim = |valid_from: Value| {
            json!({"text":"policy", "validFrom":valid_from, "validTo":unknown,
                "evidence":[{"inputId":"01900000-0000-4000-8000-000000000001","startChar":0,"endChar":6}]})
        };
        let render = |claim: Value, timeline: bool| {
            let hit = json!({"at":"2026-01-02T00:00:00Z",
                "ref":{"id":"c", "knownAt":"2026-02-01T00:00:00Z"},
                "record":{"kind":"claim", "claim":claim}});
            page("search", &json!({"hits":[hit], "timeline":timeline}), None)
                .render(Position::start(1), 4000, false, |_| "More".into())
                .unwrap()
                .0
        };
        let dated = json!({"kind":"absolute","value":"2026-01-01"});
        for timeline in [false, true] {
            assert!(!render(claim(unknown.clone()), timeline).contains("Validity:"));
            assert!(
                render(claim(dated.clone()), timeline)
                    .contains("Validity: [`2026-01-01`, unknown)\n")
            );
        }
        let search = render(claim(unknown.clone()), false);
        assert!(search.contains("Evidence spans: 1\n") && !search.contains("Source:"));
        let timeline = render(claim(unknown.clone()), true);
        assert!(!timeline.contains("Evidence spans:") && timeline.contains("Source: `m_"));

        let mut record_value = claim(unknown.clone());
        record_value["kind"] = json!("claim");
        let detail = &record(
            &json!({"ref":{"id":"c"}, "knownAt":"2026-02-01T00:00:00Z", "record":record_value}),
        )[0]
        .metadata;
        assert!(
            detail.contains("Validity: [unknown, unknown)\n")
                && detail.contains("Evidence spans: 1\n")
        );
    }

    #[test]
    fn search_cut_at_the_limit_does_not_claim_to_be_complete() {
        let hit = serde_json::json!({
            "ref":{"kind":"memory","id":"01900000-0000-4000-8000-000000000001"},
            "record":{"kind":"memory","attributes":{"savedAt":"2026-01-01T00:00:00.000Z"},
            "excerpt":{"text":"body","start":0,"end":4,"total":4,"omittedBefore":false,"omittedAfter":false}},
            "unverified":false,"lexical":1.0
        });
        let last_page = |candidates: u64| {
            let value = serde_json::json!({
                "knownAt":"2026-01-01T00:00:00.000Z",
                "candidates":candidates,
                "searchRoute":{"lexical":true,"semantic":"disabled"},
                "diagnostics":[],
                "hits":[hit.clone(), hit.clone()]
            });
            let (text, next) = page("search", &value, None)
                .render(Position::start(1), 1000, false, |_| "Continue\n".into())
                .unwrap();
            assert!(next.is_none());
            text
        };

        let cut = last_page(42);
        assert!(
            cut.ends_with("Top 2 of 42 candidates shown. Narrow the query or raise limit.\n"),
            "{cut}"
        );
        assert!(!cut.contains(COMPLETE), "{cut}");
        assert!(last_page(2).ends_with(COMPLETE));
    }
}
