use super::{Error, Online, Result, Scope};
use crate::{cli_admin::text, cli_setup};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(in crate::cli_remote) struct Plan<'a> {
    pub local: &'a Scope,
    pub target: Option<&'a Scope>,
    pub name: String,
}

#[derive(Debug)]
pub(in crate::cli_remote) enum SelectionError {
    Invalid,
    Unusable,
}

fn label(scope: &Scope) -> String {
    format!("{} ({})", text(&scope.name), scope.scope_id)
}

impl Plan<'_> {
    pub fn description(&self) -> String {
        let local = self.local;
        let destination = match self.target {
            Some(scope) => format!(
                "{} [allowGeneration={}, allowEmbedding={}]",
                label(scope),
                scope.allow_generation,
                scope.allow_embedding
            ),
            None => format!(
                "new {} [allowCapture={}, allowGeneration={}, allowEmbedding={}]",
                text(&self.name),
                local.allow_capture,
                local.allow_generation,
                local.allow_embedding
            ),
        };
        format!(
            "{} ({} memories) -> {destination}",
            label(local),
            local.pending
        )
    }
}

fn lookup<'a>(scopes: &'a [Scope], key: &str) -> Result<&'a Scope> {
    let id = key.parse::<Uuid>().ok();
    scopes
        .iter()
        .find(|s| Some(s.scope_id) == id)
        .or_else(|| scopes.iter().find(|s| s.name == key))
        .ok_or_else(|| Error::usage(format!("Unknown Scope: {}", text(key))))
}

fn pair_label(main: &Scope, log: Option<&Scope>) -> String {
    match log {
        Some(log) => format!("{} + {}", label(main), label(log)),
        None => label(main),
    }
}

fn main_id(scope: &Scope) -> Uuid {
    scope.log_of.unwrap_or(scope.scope_id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Existing(Uuid),
    New,
}

fn destination(upstream: &[Scope], key: &str) -> Result<Choice> {
    if key == "new" {
        return Ok(Choice::New);
    }
    Ok(Choice::Existing(main_id(lookup(upstream, key)?)))
}

fn unique_name(local: &str, used: &mut BTreeSet<String>) -> String {
    if used.insert(local.to_owned()) {
        return local.to_owned();
    }
    // Leave room for the generated "-log-xxxxxx" suffix.
    for n in 2.. {
        let suffix = format!(" ({n})");
        let prefix: String = local.chars().take(53 - suffix.len()).collect();
        let candidate = format!("{prefix}{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

fn fixed_target(main: &Scope, log: Option<&Scope>, upstream: &[Scope]) -> Result<Option<Uuid>> {
    let mut fixed = None;
    for source in std::iter::once(main).chain(log) {
        let found = upstream
            .iter()
            .find(|s| s.scope_id == source.scope_id)
            .or_else(|| upstream.iter().find(|s| Some(s.scope_id) == source.mapped));
        if let Some(scope) = found {
            let id = main_id(scope);
            if source.log_of.is_some() != scope.log_of.is_some()
                || fixed.replace(id).is_some_and(|old| old != id)
            {
                return Err(Error::state(format!(
                    "Scope pair changed for {}.",
                    label(main)
                )));
            }
        }
    }
    Ok(fixed)
}

fn pairs(local: &[Scope]) -> impl Iterator<Item = (&Scope, Option<&Scope>)> {
    local
        .iter()
        .filter(|s| s.log_of.is_none())
        .map(|main| (main, local.iter().find(|s| s.log_of == Some(main.scope_id))))
}

pub(super) fn target_permissions(upstream: &[Scope]) -> BTreeMap<Uuid, serde_json::Value> {
    upstream
        .iter()
        .map(|s| {
            (
                s.scope_id,
                serde_json::json!([s.name, s.log_of, s.allow_generation, s.allow_embedding]),
            )
        })
        .collect()
}

pub(in crate::cli_remote) fn preview(
    local: &[Scope],
    upstream: &[Scope],
    resend: bool,
) -> Result<(serde_json::Value, serde_json::Value)> {
    use serde_json::json;
    let summary = |s: &Scope| json!({"scopeId":s.scope_id,"name":s.name});
    let has_log = |id| upstream.iter().any(|s| s.log_of == Some(id));
    let permission = |s: &Scope| {
        let mut item = json!({
            "scopeId":s.scope_id,
            "name":s.name,
            "allowCapture":s.allow_capture,
            "allowGeneration":s.allow_generation,
            "allowEmbedding":s.allow_embedding
        });
        if let Some(main) = s.log_of {
            item["logOf"] = json!(main);
        }
        item
    };
    let mut scopes = Vec::new();
    let mut routes = BTreeMap::new();
    let mut created = Vec::new();
    for (main, log) in pairs(local) {
        let count = main.pending + log.map_or(0, |s| s.pending);
        let target = fixed_target(main, log, upstream)?;
        if count == 0 && target.is_none() {
            continue;
        }
        let mut item = summary(main);
        item["count"] = json!(count);
        if let Some(id) = target {
            let scope = upstream
                .iter()
                .find(|s| s.scope_id == id && s.log_of.is_none())
                .ok_or_else(|| Error::state("Missing upstream main Scope."))?;
            item["target"] = summary(scope);
        }
        routes.insert(
            main.scope_id,
            (
                main.name.as_str(),
                main.pending,
                &main.pending_digest,
                log.map(|s| (s.scope_id, &s.name, s.pending, &s.pending_digest)),
                target,
            ),
        );
        if count > 0 {
            scopes.push(item);
            let main = target.is_none().then_some(main);
            let log = log.filter(|_| target.is_none_or(|id| !has_log(id)));
            created.extend(main.into_iter().chain(log).map(permission));
        }
    }
    let targets = upstream
        .iter()
        .filter(|s| s.log_of.is_none())
        .map(|s| json!({"scopeId":s.scope_id,"name":s.name,"hasLog":has_log(s.scope_id)}))
        .collect::<Vec<_>>();
    let existing = upstream.iter().map(permission).collect::<Vec<_>>();
    let pairs = target_permissions(upstream);
    Ok((
        json!({"resend":resend,"scopes":scopes,"targets":targets,"created":created,"existing":existing}),
        json!([resend, routes, pairs, created]),
    ))
}

pub(in crate::cli_remote) fn selected<'a>(
    local: &'a [Scope],
    upstream: &'a [Scope],
    choices: &serde_json::Value,
) -> std::result::Result<Vec<Plan<'a>>, SelectionError> {
    let choices = choices.as_object().ok_or(SelectionError::Invalid)?;
    let mut map = BTreeMap::new();
    for (main, log) in pairs(local) {
        if (main.pending == 0 && log.is_none_or(|s| s.pending == 0))
            || fixed_target(main, log, upstream)
                .map_err(|_| SelectionError::Invalid)?
                .is_some()
        {
            continue;
        }
        let id = main.scope_id.to_string();
        let target = choices
            .get(&id)
            .and_then(serde_json::Value::as_str)
            .ok_or(SelectionError::Invalid)?;
        let choice = if target == "new" {
            Choice::New
        } else {
            let id = target.parse().map_err(|_| SelectionError::Invalid)?;
            if !upstream
                .iter()
                .any(|s| s.log_of.is_none() && s.scope_id == id)
            {
                return Err(SelectionError::Invalid);
            }
            Choice::Existing(id)
        };
        map.insert(main.scope_id, choice);
    }
    if choices.len() != map.len() {
        return Err(SelectionError::Invalid);
    }
    resolve(local, upstream, &map, false).map_err(|_| SelectionError::Unusable)
}

pub(super) fn plan<'a>(
    local: &'a [Scope],
    upstream: &'a [Scope],
    args: &Online,
) -> Result<Vec<Plan<'a>>> {
    let mut choices = BTreeMap::new();
    for pair in &args.map {
        let (from, to) = pair
            .split_once('=')
            .ok_or_else(|| Error::usage("Use --map LOCAL=UPSTREAM or --map LOCAL=new."))?;
        let id = main_id(lookup(local, from)?);
        let choice = destination(upstream, to)?;
        if choices.insert(id, choice).is_some_and(|old| old != choice) {
            return Err(Error::usage("Conflicting --map values for one Scope pair."));
        }
    }
    resolve(local, upstream, &choices, args.confirm.interactive())
}

fn resolve<'a>(
    local: &'a [Scope],
    upstream: &'a [Scope],
    choices: &BTreeMap<Uuid, Choice>,
    interactive: bool,
) -> Result<Vec<Plan<'a>>> {
    let mut names = upstream.iter().map(|s| s.name.clone()).collect();
    let available = upstream
        .iter()
        .filter(|s| s.log_of.is_none())
        .map(|main| {
            pair_label(
                main,
                upstream.iter().find(|s| s.log_of == Some(main.scope_id)),
            )
        })
        .chain(["new".into()])
        .collect::<Vec<_>>()
        .join(", ");
    let mut missing = Vec::new();
    let mut result = Vec::new();
    let mut new_logs = BTreeSet::new();
    for (main, log) in pairs(local) {
        if main.pending == 0 && log.is_none_or(|s| s.pending == 0) {
            continue;
        }
        let fixed = fixed_target(main, log, upstream)?;
        let requested = choices.get(&main.scope_id).copied();
        let choice = if let Some(id) = fixed {
            // A repeated LOCAL=new must reuse the ID saved before the first batch.
            if matches!(requested, Some(Choice::Existing(other)) if other != id) {
                return Err(Error::usage(format!(
                    "{} is already mapped to {id}.",
                    label(main)
                )));
            }
            Choice::Existing(id)
        } else if let Some(choice) = requested {
            choice
        } else if interactive {
            eprintln!("Upstream Scopes: {available}");
            let answer = cli_setup::ask(
                &format!("Destination for {} (name, ID or new)", label(main)),
                None,
                &[],
            )?;
            destination(upstream, &answer)?
        } else {
            missing.push(pair_label(main, log));
            continue;
        };
        let (target, name) = match choice {
            Choice::Existing(id) => {
                let scope = upstream
                    .iter()
                    .find(|s| s.scope_id == id)
                    .ok_or_else(|| Error::state("Missing upstream main Scope."))?;
                (Some(scope), scope.name.clone())
            }
            Choice::New => (None, unique_name(&main.name, &mut names)),
        };
        result.push(Plan {
            local: main,
            target,
            name: name.clone(),
        });
        if let Some(log) = log {
            let paired =
                target.and_then(|t| upstream.iter().find(|s| s.log_of == Some(t.scope_id)));
            if paired.is_none() && (name.chars().count() > 53 || !new_logs.insert(name.clone())) {
                return Err(Error::usage(format!(
                    "Cannot create a paired log Scope for {}. Choose another destination.",
                    text(&name)
                )));
            }
            result.push(Plan {
                local: log,
                target: paired,
                name: paired.map_or_else(|| unique_name(&log.name, &mut names), |s| s.name.clone()),
            });
        }
    }
    if !missing.is_empty() {
        return Err(Error::usage(format!(
            "Missing --map LOCAL=UPSTREAM for: {}. Upstream Scopes: {available}. Still offline. Retry memnive remote online --upload.",
            missing.join(", ")
        )));
    }
    if local
        .iter()
        .any(|s| s.pending > 0 && !result.iter().any(|p| p.local.scope_id == s.scope_id))
    {
        return Err(Error::state("Missing local main Scope."));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_args::Confirm;

    fn scope(name: &str, log_of: Option<Uuid>) -> Scope {
        Scope {
            scope_id: Uuid::new_v4(),
            name: name.into(),
            log_of,
            allow_capture: log_of.is_some(),
            allow_generation: true,
            allow_embedding: false,
            pending: 1,
            pending_digest: String::new(),
            mapped: None,
        }
    }

    fn args(map: Vec<String>) -> Online {
        Online {
            upload: true,
            no_upload: false,
            upload_database: false,
            map,
            confirm: Confirm {
                json: true,
                yes: true,
            },
        }
    }

    #[test]
    fn dashboard_reviews_routes_before_creating_any_scopes() {
        use serde_json::json;
        let main = scope("work", None);
        let log = scope("archive", Some(main.scope_id));
        let mut local = [main, log, scope("other", None)];
        let target = scope("known", None);
        let upstream = [scope("history", Some(target.scope_id)), target];
        let (summary, key) = preview(&local, &upstream, true).unwrap();
        assert_eq!(summary["scopes"][0]["count"], 2);
        assert_eq!(summary["targets"].as_array().unwrap().len(), 1);
        let selections = json!({(local[0].scope_id.to_string()):upstream[1].scope_id,(local[2].scope_id.to_string()):"new"});
        let routes = selected(&local, &upstream, &selections).unwrap();
        assert_eq!(routes[1].target.unwrap().scope_id, upstream[0].scope_id);
        assert!(routes[2].target.is_none());
        assert!(selected(&local, &upstream[..1], &selections).is_err());
        local[0].pending_digest = "replacement".into();
        assert_ne!(preview(&local, &upstream, true).unwrap().1, key);
        local[0].pending_digest.clear();
        local[0].mapped = Some(upstream[1].scope_id);
        assert_ne!(preview(&local, &upstream, true).unwrap().1, key);
        assert!(selected(&local, &upstream, &selections).is_err());
        let (fixed, key) = preview(&local, &upstream, false).unwrap();
        assert_eq!(
            fixed["scopes"][0]["target"]["scopeId"],
            fixed["targets"][0]["scopeId"]
        );
        local[0].pending = 0;
        local[1].pending = 0;
        assert_ne!(preview(&local, &upstream, false).unwrap().1, key);
    }

    #[test]
    fn preview_lists_only_scopes_that_may_be_created() {
        use serde_json::json;
        let new_main = scope("new-main", None);
        let new_log = scope("new-log", Some(new_main.scope_id));
        let mut missing_pair_main = scope("missing-pair", None);
        let missing_pair_log = scope("missing-pair-log", Some(missing_pair_main.scope_id));
        let no_log_target = scope("no-log-target", None);
        missing_pair_main.mapped = Some(no_log_target.scope_id);
        let mut existing_pair_main = scope("existing-pair", None);
        let existing_pair_log = scope("existing-pair-log", Some(existing_pair_main.scope_id));
        let pair_target = scope("pair-target", None);
        let pair_target_log = scope("pair-target-log", Some(pair_target.scope_id));
        existing_pair_main.mapped = Some(pair_target.scope_id);
        let mut existing_pair_log = existing_pair_log;
        existing_pair_log.mapped = Some(pair_target_log.scope_id);

        let local = [
            new_main,
            new_log,
            missing_pair_main,
            missing_pair_log,
            existing_pair_main,
            existing_pair_log,
        ];
        let upstream = [no_log_target, pair_target, pair_target_log];
        let (summary, _) = preview(&local, &upstream, false).unwrap();
        let created = summary["created"].as_array().unwrap();
        assert_eq!(
            created
                .iter()
                .map(|item| item["scopeId"].clone())
                .collect::<Vec<_>>(),
            vec![
                json!(local[0].scope_id),
                json!(local[1].scope_id),
                json!(local[3].scope_id),
            ]
        );
        assert_eq!(created[0]["allowGeneration"], true);
        assert_eq!(created[0]["allowCapture"], false);
        assert_eq!(created[0].get("logOf"), None);
        assert_eq!(created[1]["logOf"], json!(local[0].scope_id));
        assert_eq!(created[2]["logOf"], json!(local[2].scope_id));
        assert_eq!(summary["targets"][0]["hasLog"], false);
        assert_eq!(summary["targets"][1]["hasLog"], true);
    }

    #[test]
    fn preview_rechecks_created_permissions_and_pending_counts() {
        let main = scope("local", None);
        let log = scope("archive", Some(main.scope_id));
        let target = scope("existing", None);
        let mut local = [main, log];
        local[0].mapped = Some(target.scope_id);
        let upstream = [target];
        let (_, initial) = preview(&local, &upstream, false).unwrap();
        assert_eq!(
            preview(&local, &upstream, false).unwrap().0["created"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        local[0].allow_generation = false;
        assert_eq!(preview(&local, &upstream, false).unwrap().1, initial);
        local[1].allow_embedding = true;
        let created_permission_changed = preview(&local, &upstream, false).unwrap().1;
        assert_ne!(created_permission_changed, initial);
        local[1].pending += 1;
        assert_ne!(
            preview(&local, &upstream, false).unwrap().1,
            created_permission_changed
        );

        let complete_main = scope("complete", None);
        let mut complete_log = scope("complete-log", Some(complete_main.scope_id));
        let complete_target = scope("complete-target", None);
        let complete_target_log = scope("complete-target-log", Some(complete_target.scope_id));
        let mut complete_main = complete_main;
        complete_main.mapped = Some(complete_target.scope_id);
        complete_log.mapped = Some(complete_target_log.scope_id);
        let mut local = [complete_main, complete_log];
        let upstream = [complete_target, complete_target_log];
        let (_, complete_key) = preview(&local, &upstream, false).unwrap();
        local[0].allow_generation = !local[0].allow_generation;
        local[1].allow_embedding = !local[1].allow_embedding;
        assert_eq!(preview(&local, &upstream, false).unwrap().1, complete_key);
    }

    #[test]
    fn existing_target_and_log_permissions_are_shown_and_reconfirmed() {
        let main = scope("main", None);
        let log = scope("log", Some(main.scope_id));
        let mut upstream = [main, log];
        let local = [scope("local", None)];
        let (details, key) = preview(&local, &upstream, false).unwrap();
        for i in 0..2 {
            assert_eq!(details["existing"][i]["allowGeneration"], true);
            assert_eq!(details["existing"][i]["allowEmbedding"], false);
            upstream[i].allow_generation = false;
            assert_ne!(preview(&local, &upstream, false).unwrap().1, key);
            upstream[i].allow_generation = true;
            upstream[i].allow_embedding = true;
            assert_ne!(preview(&local, &upstream, false).unwrap().1, key);
            upstream[i].allow_embedding = false;
        }
    }

    #[test]
    fn preview_detects_new_log_creation_when_pending_memories_appear() {
        let main = scope("local", None);
        let log = scope("archive", Some(main.scope_id));
        let mut local = [main, log];
        local[0].pending = 0;
        local[1].pending = 0;
        let target = scope("existing", None);
        local[0].mapped = Some(target.scope_id);
        let upstream = [target];
        let initial = preview(&local, &upstream, false).unwrap();
        assert!(initial.0["created"].as_array().unwrap().is_empty());
        local[1].pending = 1;
        let now_requires_log = preview(&local, &upstream, false).unwrap();
        assert_ne!(now_requires_log.1, initial.1);
        assert_eq!(now_requires_log.0["created"].as_array().unwrap().len(), 1);
        assert_eq!(
            now_requires_log.0["created"][0]["scopeId"],
            local[1].scope_id.to_string()
        );
    }

    #[test]
    fn names_alone_never_map_and_all_missing_pairs_are_listed() {
        let mut main = scope("work", None);
        main.pending = 0;
        let log = scope("archive", Some(main.scope_id));
        let local = [main, log, scope("other", None)];
        let upstream = [scope("work", None)];
        let err = plan(&local, &upstream, &args(vec![])).err().unwrap();
        for id in [local[0].scope_id, local[2].scope_id, upstream[0].scope_id] {
            assert!(err.message.contains(&id.to_string()), "{}", err.message);
        }
        let mapped = plan(
            &local,
            &upstream,
            &args(vec![
                "work=new".into(),
                format!("{}=work", local[2].scope_id),
            ]),
        )
        .unwrap();
        assert_eq!(mapped[0].name, "work (2)");
        assert!(mapped[1].description().contains("allowCapture=true"));
        assert_eq!(mapped[2].target.unwrap().scope_id, upstream[0].scope_id);
    }

    #[test]
    fn pairs_follow_ids_and_reuse_the_recorded_destination_on_retry() {
        let main = scope("local", None);
        let log = scope("log", Some(main.scope_id));
        let mut local = [main, log];
        let target = scope("renamed", None);
        let paired = scope("archive", Some(target.scope_id));
        let upstream = [target, paired, scope("elsewhere", None)];
        let check = |local: &[Scope], values: Vec<String>| {
            let mapped = plan(local, &upstream, &args(values)).unwrap();
            assert_eq!(mapped.len(), 2);
            for (item, expected) in mapped.iter().zip(&upstream) {
                assert_eq!(item.target.unwrap().scope_id, expected.scope_id);
            }
        };
        check(&local, vec![format!("log={}", upstream[1].scope_id)]);
        local[0].mapped = Some(upstream[0].scope_id);
        check(&local, vec!["local=new".into()]);
        assert!(plan(&local, &upstream, &args(vec!["local=elsewhere".into()])).is_err());
        local[0].mapped = None;
        local[0].scope_id = upstream[0].scope_id;
        local[1].log_of = Some(local[0].scope_id);
        check(&local, vec![]);
    }
}
