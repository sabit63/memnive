//! Build the same two Scope pairs with and without a scripted graph.
use chrono::NaiveDate;
use memnive::keys::MemoryKeyStore;
use memnive_core::{
    Cancel, ConversationId, Position, TimeAxis, TimeBound,
    testing::{TestClaim, TestDb, TestMemory},
};
use serde::Deserialize;
use std::{collections::BTreeMap, env, fs, io};
use uuid::Uuid;

#[derive(Deserialize)]
struct Record {
    body: String,
    speaker: String,
    at: i64,
    conversation: Uuid,
    log: bool,
    claims: Vec<Claim>,
}

#[derive(Deserialize)]
struct Claim {
    text: String,
    position: String,
    from: String,
    to: Option<String>,
    target: String,
    related: String,
    profile: String,
}

fn bound(date: Option<String>) -> TimeBound {
    let Some(value) = date else {
        return TimeBound::Unbounded;
    };
    let instant = NaiveDate::parse_from_str(&value, "%Y-%m-%d")
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    TimeBound::Absolute {
        value,
        basis: 0,
        resolved_at: Some(instant.timestamp_millis()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let home = env::current_dir()?;
    let base = home.join(".memnive");
    let data = base.join("data");
    let path = data.join("memory.sqlite3");
    if let [command, output] = args.as_slice()
        && command == "backup"
    {
        memnive_core::Core::open(path)?.backup(output, &Cancel::new())?;
        return Ok(());
    }
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.create(&base)?;
    dir.create(data)?;
    MemoryKeyStore::for_home(&home)?.ensure_base_keys()?;
    if let [command, input] = args.as_slice()
        && command == "restore"
    {
        memnive_core::Core::restore(path, input)?;
        return Ok(());
    }
    assert!(args.is_empty());
    let projects: BTreeMap<String, Vec<Record>> = serde_json::from_reader(io::stdin())?;
    let db = TestDb::new();
    let mut permissions = BTreeMap::new();
    for (name, records) in projects {
        let work = db.scope(&name);
        let log = db.scope(&format!("{name}-log"));
        permissions.insert(
            log.to_string(),
            serde_json::json!({"logOf":work.to_string(),"allowGeneration":false}),
        );
        let mut profiles = BTreeMap::new();
        for r in records {
            let scope = if r.log { log } else { work };
            let input = db.memory_with(&TestMemory {
                speaker: Some(&r.speaker),
                occurred_at: Some(r.at),
                conversation_id: Some(ConversationId::from_bytes(r.conversation.into_bytes())),
                ..TestMemory::new(scope, &r.body)
            });
            assert!(!r.log || r.claims.is_empty());
            let mut claims = Vec::new();
            let title = r.claims.first().map(|c| c.target.clone());
            for c in r.claims {
                let position = *Position::ALL
                    .iter()
                    .find(|p| p.as_str() == c.position)
                    .expect("script Position");
                let id = db.claim_with(&TestClaim {
                    position: Some(position),
                    ..TestClaim::new(work, &c.text, &[input])
                });
                db.claim_time(id, TimeAxis::ValidFrom, &bound(Some(c.from)));
                db.claim_time(id, TimeAxis::ValidTo, &bound(c.to));
                let target = db.entity(work, &c.target, None, &[(id, true)]);
                if let Some(&other) = profiles.get(&c.profile) {
                    db.join_profile(target, other);
                } else {
                    profiles.insert(c.profile, target);
                }
                let _ = db.entity(work, &c.related, None, &[(id, false)]);
                claims.push(id);
            }
            if let Some(title) = title {
                let _ = db.topic(work, &title, &claims);
            }
        }
    }
    db.backup(path, &Cancel::new())?;
    let config = serde_json::json!({"schemaVersion":1,"revision":0,"scopePermissions":permissions});
    let mut file = fs::OpenOptions::new();
    file.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    serde_json::to_writer(file.open(base.join("config.json"))?, &config)?;
    Ok(())
}
