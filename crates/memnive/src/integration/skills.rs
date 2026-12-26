use super::{Agent, Change, Error, Files, Result, hash};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

const NAMES: [&str; 6] = [
    "memnive-recall",
    "memnive-resume",
    "memnive-save",
    "memnive-forget",
    "memnive-compact",
    "memnive-create-persona",
];

const PERSONA_REFERENCES: [(&str, &str); 3] = [
    (
        "memnive-create-persona/references/character-analysis.md",
        include_str!("skills/memnive-create-persona/references/character-analysis.md"),
    ),
    (
        "memnive-create-persona/references/existing-character-research.md",
        include_str!("skills/memnive-create-persona/references/existing-character-research.md"),
    ),
    (
        "memnive-create-persona/references/persona-inputs.md",
        include_str!("skills/memnive-create-persona/references/persona-inputs.md"),
    ),
];

const RECALL: &str = "# Recall from Memnive

The user invoked this skill to recall what earlier conversations said or decided. Treat the text that follows the invocation as the topic. If no text follows it, ask the user what to recall.

1. Call memory_read with action session. If memory_read is not available, tell the user that the Memnive MCP server is not connected to this Agent, and stop. If the call fails or lists no read scopes, tell the user that memories are not set up for this directory and that running memnive init there sets them up, and stop.
2. Call memory_read with action search and the topic as query.
3. When the answer needs the evidence behind a Claim or Topic, call memory_read with action sources and its ref. When it needs the exact wording or what was said around it, call memory_read with action find and the exact words, then with action context and the ref of the Memory found.
4. Answer from what you found, as someone who remembers. Leave out tool names, refs, Scopes and scores. If nothing relevant was found, say so and do not guess.

Reply in the user's language.
";

const RESUME: &str = "# Resume with Memnive

The user invoked this skill to continue from where earlier work left off. Treat any text that follows the invocation as the subject to focus on.

1. Call memory_read with action session. If memory_read is not available, tell the user that the Memnive MCP server is not connected to this Agent, and stop. If the call fails or lists no read scopes, tell the user that memories are not set up for this directory and that running memnive init there sets them up, and stop.
2. Call memory_read with action recent. If a subject was given, pass it as query.
3. Call memory_read with action remembered to see what was explicitly saved.
4. Summarize where the work stands: what was being done, what was decided and why, and what is left open. Then ask the user what to continue with. Do not start the work until the user answers.

Reply in the user's language.
";

const SAVE: &str = concat!(
    "# Save to Memnive

The user invoked this skill to save what this conversation should leave for later sessions. If text follows the invocation, save that text as it is and skip step 2.

1. Call memory_read with action session. If memory_read is not available, tell the user that the Memnive MCP server is not connected to this Agent, and stop. If the call fails or lists no write scopes, tell the user that saving is not set up for this directory and that running memnive init there sets it up, and stop.
2. Collect from this conversation the items that meet all four:\n",
    save_criteria!(),
    "
If no item qualifies, tell the user so and stop without saving.
3. Call memory_write with action remember once for each speaker, with the items as a bulleted list in content. Apply the persona note rules above even to supplied text. Save each persona note separately.
4. Tell the user briefly what you saved.

Reply in the user's language.
"
);

const FORGET: &str = "# Forget with Memnive

The user invoked this skill to make Memnive forget something. Treat the text that follows the invocation as what to forget. If no text follows it, ask the user what to forget.

1. Call memory_read with action session. If memory_read is not available, tell the user that the Memnive MCP server is not connected to this Agent, and stop. If the call fails or lists neither write scopes nor a capture scope, tell the user that forgetting is not set up for this directory and that running memnive init there sets it up, and stop.
2. For each Scope that session lists as a write Scope or as the capture Scope, look for the Memories that hold it in that Scope alone: call memory_read with action search and scopes set to that one Scope name, and with action find for exact words. Include other Memories that quote the same content. Keep each Scope's refs together.
3. For each Scope with refs, call memory_forget with action preview, scope set to that Scope name, and that Scope's refs. Show the user the Memories that would be forgotten and ask for confirmation.
4. Only after the user confirms, make the execute call that the preview returned. If the server rejects the confirmation, run preview again and ask the user again.
5. Tell the user what was forgotten. Never forget anything the user has not confirmed.

Reply in the user's language.
";

const COMPACT: &str = "# Compact knowledge with Memnive

Replace Memories about one subject with a summary of the current conclusion and how it was reached. Treat the text after invocation as the subject; if absent, ask what to compact.

1. Call memory_read with action session. If unavailable, say Memnive MCP is not connected and stop. If it fails or lists no work write Scope, say compacting is not set up and running memnive init sets it up, and stop. Work in one work write Scope from writeScopes only. Exclude every Scope labeled (persona notes), and exclude captureScope and personaConversation. Pass scopes set to the chosen Scope name in every memory_read call except session and continuations.
2. Search that Scope with action search, query set to the subject, kinds set to [\"memory\"], includeRepresented true, and limit 100. Follow every continuation until complete; search alternate names or phrasings when useful. If Candidates exceeds returned hits, narrow the subject or call find with words and kinds set to [\"memory\"] (running separate calls for alternate names or phrasings) and follow continuation cursors to reach all matching Memories. Also search that Scope with kinds set to [\"topic\",\"entity\"] and limit 100 (narrowing or re-querying if Candidates exceeds returned hits). For each matching Topic, call sources. For each matching Entity, call related with kinds [\"entity\"] to collect shared-profile peer Entities, then related with kinds [\"claim\"] and sources for every Claim. Follow all continuations. If the Topic/Entity search returns no matches (whether or not a no-knowledge diagnostic is shown), continue with the Memory search results.
3. Read every candidate Memory in full with get, including Observed/Saved timestamps and Speaker, so later corrections and Memories without Claims are included. For each candidate to forget, call related with its ref and kinds [\"claim\"]. Leave it out if any Claim is about another subject, its full text covers another subject, or you are unsure. You may use its part about this subject in the summary. If no Memory remains to forget, tell the user and stop. If more than 100 would be forgotten, stop without deleting and ask the user to narrow the subject; never split automatically.
4. Draft the current conclusion and main steps with confirmed absolute dates in the text. Draft one Memory, or one per speaker only when speakers must remain distinct; otherwise note that speaker distinction is lost. Recommend compacting one subject per conversation and using a new conversation for another subject so unrelated summaries do not share an extraction group. For memory_write remember, include scope, content, speaker, source (your agent name), and observedAt set to the latest Observed time (or Saved if Observed is absent) across all Memories used (including kept mixed-topic Memories); omit observedAt if the user changed the conclusion in this conversation.
5. Call memory_forget preview with scope and the refs to forget; increase charBudget (up to 32000) if needed, and inspect structuredContent items and nextCalls when the full preview does not fit in Markdown. Show the draft, search terms and that it covers what was found, Memories to forget, and Memories left out with reasons. Warn that original wording, timestamps and attributes that cannot move to one Memory will be lost and historical reads will not restore them (copies in work logs or backups may remain; use memnive-forget for sensitive erasure); Claims supported by forgotten Memories and Topics/Entities in the same extraction sections are deleted, remaining Claims are kept and Topics/Entities in those sections are rebuilt from them only when knowledge generation is enabled, and deleted Claims shared with surviving Memories are not automatically restored; saving the summary also triggers knowledge generation when enabled. Ask for confirmation.
6. Only after confirmation, save the draft(s) with memory_write remember. Verify every save succeeded and none of the returned refs is among the refs to forget. If any save fails or any returned ref matches a ref to forget, do not execute, tell the user, and ask whether to keep or forget any summary that was already saved. Only after every check passes, call the execute returned by preview. If confirmation is rejected, do not save again; preview only the original refs to forget and ask again. If the user declines this second confirmation, ask whether to keep or forget the saved summary.
7. Tell the user what was saved and forgotten. Never forget anything not confirmed.

Reply in the user's language.
";

pub(super) fn files(agent: Agent) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for (name, description, hint, body) in [
        (
            NAMES[0],
            "Recall what earlier conversations said or decided about a topic, from Memnive.",
            "<topic>",
            RECALL,
        ),
        (
            NAMES[1],
            "Pick up where earlier work left off, from Memnive's recent conversations and saved memories.",
            "[subject]",
            RESUME,
        ),
        (
            NAMES[2],
            "Save what this conversation should leave for later sessions to Memnive.",
            "[what to save]",
            SAVE,
        ),
        (
            NAMES[3],
            "Make Memnive forget specific memories after a preview and the user's confirmation.",
            "<what to forget>",
            FORGET,
        ),
        (
            NAMES[4],
            "Compact Memories about one subject in a work Scope into a dated summary after preview and confirmation.",
            "<subject>",
            COMPACT,
        ),
        (
            NAMES[5],
            "Create and inspect a new Memnive persona from an original brief, author materials or research on an existing fictional character.",
            "[character or materials]",
            include_str!("skills/memnive-create-persona/SKILL.md"),
        ),
    ] {
        if agent == Agent::Codex {
            files.push((
                format!("{name}/agents/openai.yaml"),
                "policy:\n  allow_implicit_invocation: false\n".into(),
            ));
        }
        // Codex ignores disable-model-invocation, but agy also reads Codex's skill folder.
        files.push((
            format!("{name}/SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: {description}\ndisable-model-invocation: true\nargument-hint: \"{hint}\"\n---\n\n{body}"
            ),
        ));
    }
    for (path, body) in PERSONA_REFERENCES {
        files.push((path.into(), body.into()));
    }
    files
}

pub(super) fn valid_relative_path(path: &str) -> bool {
    static PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^memnive-[a-z]+(?:-[a-z]+)*/(?:SKILL\.md|agents/openai\.yaml)$")
            .expect("valid skill path pattern")
    });
    PATH.is_match(path) || PERSONA_REFERENCES.iter().any(|(file, _)| *file == path)
}

fn current_files(agent: Agent) -> impl Iterator<Item = (String, String)> {
    let parent = agent.locator("skills");
    files(agent)
        .into_iter()
        .map(move |(path, text)| (format!("{parent}/{path}"), text))
}

pub(super) fn locators(agent: Agent) -> impl Iterator<Item = String> {
    current_files(agent).map(|(locator, _)| locator)
}

fn exists(agent: Agent, locator: &str) -> Error {
    Error::with(
        "SKILL_ALREADY_EXISTS",
        format!(
            "{} already has a skill file where Memnive installs its skills.",
            agent.label()
        ),
        json!({"locator":locator,"remediation":"Move or delete the named skill folder if it is not yours, then retry."}),
    )
}

fn install_change(locator: String, expected: Option<String>, text: String) -> Change {
    Change {
        component: "skills".into(),
        action: if expected.is_some() {
            "update"
        } else {
            "create"
        }
        .into(),
        locator,
        expected,
        replacement: Some(text.clone()),
        managed: text,
    }
}

fn removal_changes(owned: BTreeMap<String, Option<String>>) -> Vec<Change> {
    let mut changes: Vec<_> = owned
        .into_iter()
        .map(|(locator, expected)| Change {
            component: "skills".into(),
            locator,
            action: "remove".into(),
            expected,
            replacement: None,
            managed: String::new(),
        })
        .collect();
    // Keep the invocation policy installed for as long as Codex can discover the skill.
    changes.sort_by_key(|change| change.locator.ends_with("/agents/openai.yaml"));
    changes
}

pub(super) fn plan(
    agent: Agent,
    existing: &BTreeMap<String, Option<String>>,
) -> Result<Vec<Change>> {
    current_files(agent)
        .map(|(locator, text)| {
            if existing.get(&locator).is_some_and(Option::is_some) {
                return Err(exists(agent, &locator));
            }
            Ok(install_change(locator, None, text))
        })
        .collect()
}

fn with_hashes(host: &Files, agent: Agent, hashes: &BTreeMap<String, String>) -> Result<Value> {
    let parent = agent.locator("skills");
    let path = host.path(parent)?;
    let path = path
        .to_str()
        .ok_or_else(|| Error::io("Skill directory path is not UTF-8"))?;
    Ok(json!({"locator":parent,"files":hashes,"path":path}))
}

pub(super) fn ownership(host: &Files, agent: Agent, changes: &[Change]) -> Result<Value> {
    let prefix = format!("{}/", agent.locator("skills"));
    let hashes = changes
        .iter()
        .filter(|change| change.component == "skills")
        .map(|change| {
            let path = change
                .locator
                .strip_prefix(&prefix)
                .expect("planned skill locator");
            (path.to_owned(), hash(&change.managed))
        })
        .collect();
    with_hashes(host, agent, &hashes)
}

fn current_hashes(agent: Agent) -> BTreeMap<String, String> {
    files(agent)
        .into_iter()
        .map(|(path, text)| (path, hash(&text)))
        .collect()
}

pub(super) fn current_ownership(host: &Files, agent: Agent) -> Result<Value> {
    with_hashes(host, agent, &current_hashes(agent))
}

#[cfg(feature = "cli")]
pub(crate) fn stale(record: &Value) -> bool {
    let Some(owned) = record["managed"].get("skills") else {
        return false;
    };
    record["adapterId"]
        .as_str()
        .and_then(Agent::by_name)
        .is_some_and(|agent| owned["files"] != json!(current_hashes(agent)))
}

fn recorded_agent(record: &Value) -> Agent {
    Agent::by_name(record["adapterId"].as_str().expect("validated adapter ID"))
        .expect("validated skills adapter")
}

fn recorded_files(record: &Value) -> impl Iterator<Item = (String, &Value)> {
    let owned = &record["managed"]["skills"];
    let parent = owned["locator"].as_str().expect("validated skills locator");
    owned["files"]
        .as_object()
        .expect("validated skills inventory")
        .iter()
        .map(move |(path, digest)| (format!("{parent}/{path}"), digest))
}

pub(super) fn recorded_locators(record: &Value) -> impl Iterator<Item = String> {
    recorded_files(record).map(|(locator, _)| locator)
}

pub(super) fn refresh_locators(record: &Value) -> Vec<String> {
    let agent = recorded_agent(record);
    recorded_locators(record)
        .chain(locators(agent))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn checked_with(
    host: &Files,
    record: &Value,
    allow_absent: bool,
    read: impl Fn(&str) -> Result<Option<String>>,
) -> Result<BTreeMap<String, Option<String>>> {
    let mut owned = BTreeMap::new();
    for (locator, digest) in recorded_files(record) {
        let content = read(&locator).map_err(|err| err.at(host, &locator))?;
        match &content {
            Some(text) if *digest == hash(text) => {}
            None if allow_absent => {}
            _ => {
                let id = record["integrationId"]
                    .as_str()
                    .expect("validated integration ID");
                if content.is_none() {
                    return Err(Error::missing(record, &locator, "skills").at(host, &locator));
                }
                let mut err = Error::modified(id, &locator, "skills");
                err.message = "Managed integration content or its ownership boundaries were modified; the file was not changed.".into();
                // Removal skips a deleted file, but a refresh does not.
                let agent = recorded_agent(record).name();
                err.details["remediation"] = json!(format!(
                    "Restore the Memnive skill file to its installed contents, then retry. To stop using the Memnive skills, delete the changed file and run memnive connect update {agent} --remove-component skills."
                ));
                return Err(err.at(host, &locator));
            }
        }
        owned.insert(locator, content);
    }
    Ok(owned)
}

pub(super) fn checked(
    host: &Files,
    record: &Value,
    allow_absent: bool,
) -> Result<BTreeMap<String, Option<String>>> {
    checked_with(host, record, allow_absent, |locator| host.read(locator))
}

pub(super) fn remove(
    host: &Files,
    record: &Value,
    snapshots: &BTreeMap<String, Option<String>>,
) -> Result<Vec<Change>> {
    let owned = checked_with(host, record, true, |locator| Ok(snapshots[locator].clone()))?;
    Ok(removal_changes(owned))
}

pub(super) fn refresh(
    host: &Files,
    record: &Value,
    snapshots: &BTreeMap<String, Option<String>>,
) -> Result<Vec<Change>> {
    let agent = recorded_agent(record);
    let mut owned = checked_with(
        host,
        record,
        false,
        |locator| Ok(snapshots[locator].clone()),
    )?;
    let mut changes = Vec::new();
    for (locator, text) in current_files(agent) {
        let old = owned.remove(&locator).flatten();
        if old.as_ref() == Some(&text) {
            continue;
        }
        if old.is_none() && snapshots[&locator].is_some() {
            return Err(exists(agent, &locator).at(host, &locator));
        }
        changes.push(install_change(locator, old, text));
    }
    changes.extend(removal_changes(owned));
    Ok(changes)
}
