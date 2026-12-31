//! Seed a fresh MCP home from synthetic JSONL and an optional fixed graph.
//! Compiled as an example in a disposable copy of the workspace.
use chrono::DateTime;
use memnive::keys::MemoryKeyStore;
use memnive_core::{
    Cancel, ConversationId, InputId, ScopeId,
    testing::{TestDb, TestMemory},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Memories = BTreeMap<Uuid, (InputId, ConversationId)>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    body: String,
    conversation_id: Uuid,
    attributes: Attributes,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attributes {
    input_id: Uuid,
    saved_at: String,
    speaker: Option<String>,
    source_tag: Option<String>,
}

#[derive(Deserialize)]
struct Group {
    title: String,
    entity: String,
    claims: Vec<Claim>,
}

#[derive(Deserialize)]
struct Claim {
    body: String,
    sources: Vec<Uuid>,
}

#[derive(Default, Serialize)]
struct References {
    memories: BTreeMap<Uuid, String>,
    claims: Vec<String>,
    topics: Vec<String>,
    entities: Vec<String>,
}

fn reference(prefix: char, id: impl std::fmt::Display) -> String {
    format!("{prefix}_{}", id.to_string().replace('-', ""))
}

fn seed_memories(db: &TestDb, scope: ScopeId, path: &Path) -> Result<Memories> {
    let mut records = BTreeMap::new();
    for line in BufReader::new(fs::File::open(path)?).lines() {
        let value: serde_json::Value = serde_json::from_str(&line?)?;
        match value["kind"].as_str() {
            Some("header") if value["version"] == 2 => continue,
            Some("environment" | "footer") => continue,
            Some("memory") | None => {}
            _ => return Err("Expected a v2 JSONL fixture".into()),
        }
        let record: Record = serde_json::from_value(value)?;
        let attr = record.attributes;
        let conversation = ConversationId::from_bytes(record.conversation_id.into_bytes());
        // Like the history import fixture, preserve the original utterance time
        // separately from the time the test database learns about it.
        let at = DateTime::parse_from_rfc3339(&attr.saved_at)?.timestamp_millis();
        let input = db.memory_with(&TestMemory {
            conversation_id: Some(conversation),
            occurred_at: Some(at),
            source_tag: attr.source_tag.as_deref(),
            speaker: attr.speaker.as_deref(),
            ..TestMemory::new(scope, &record.body)
        });
        if records
            .insert(attr.input_id, (input, conversation))
            .is_some()
        {
            return Err(format!("Duplicate inputId {}", attr.input_id).into());
        }
    }
    if records.is_empty() {
        return Err("No fixture memories".into());
    }
    Ok(records)
}

fn seed_graph(
    db: &TestDb,
    scope: ScopeId,
    memories: &Memories,
    graph: Vec<Group>,
) -> Result<References> {
    let mut refs = References::default();
    for (&key, &(id, _)) in memories {
        refs.memories.insert(key, reference('m', id));
    }
    for group in graph {
        if group.claims.is_empty() {
            return Err(format!("No claims for {}", group.title).into());
        }
        let mut conversation = None;
        let mut claims = Vec::new();
        for claim in group.claims {
            if claim.sources.is_empty() {
                return Err(format!("Missing source in {}", group.title).into());
            }
            let mut evidence = Vec::new();
            for source in claim.sources {
                let &(id, chat) = memories
                    .get(&source)
                    .ok_or_else(|| format!("Unknown source {source}"))?;
                if *conversation.get_or_insert(chat) != chat {
                    return Err(format!("Mixed conversations in {}", group.title).into());
                }
                evidence.push(id);
            }
            let id = db.claim(scope, &claim.body, &evidence);
            claims.push(id);
            refs.claims.push(reference('c', id));
        }
        let topic = db.topic(scope, &group.title, &claims);
        let links = claims.into_iter().map(|id| (id, true)).collect::<Vec<_>>();
        let entity = db.entity(scope, &group.entity, None, &links);
        refs.topics.push(reference('t', topic));
        refs.entities.push(reference('e', entity));
    }
    Ok(refs)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
    let [input, graph, output] = args.as_slice() else {
        return Err("Usage: mcp-recall-graph <input.jsonl> <graph.json> <home>/.memnive/data/memory.sqlite3".into());
    };
    if !output.ends_with(".memnive/data/memory.sqlite3") {
        return Err("Expected a fresh home with output .memnive/data/memory.sqlite3".into());
    }
    let home = output.ancestors().nth(3).unwrap().canonicalize()?;
    let db = TestDb::new();
    let work = db.scope("work");
    let scope = db.scope("work-log");
    let memories = seed_memories(&db, scope, input)?;
    let groups = serde_json::from_reader(fs::File::open(graph)?)?;
    let refs = seed_graph(&db, scope, &memories, groups)?;

    // Refuse to write in an existing installation, including a redirected one.
    let mut private = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
    private.create(home.join(".memnive"))?;
    private.create(home.join(".memnive/data"))?;
    MemoryKeyStore::for_home(&home)?.ensure_base_keys()?;
    // recent reads log Scopes only. This fixture never enables automatic
    // capture, generation or embedding.
    let config = serde_json::json!({
        "schemaVersion": 1, "revision": 0,
        "scopePermissions": {scope.to_string(): {"logOf": work.to_string()}}
    });
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    serde_json::to_writer(options.open(home.join(".memnive/config.json"))?, &config)?;
    db.backup(output, &Cancel::new())?;
    println!("{}", serde_json::to_string(&refs)?);
    Ok(())
}
