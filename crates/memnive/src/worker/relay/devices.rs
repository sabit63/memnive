use super::{Environment, config};
use crate::{
    error::{DispatchError, DispatchResult},
    platform::{PlatformPaths, WorkerLease},
};
use chrono::{SecondsFormat, Utc};
use memnive_protocol::relay::Admission;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

const FILE: &str = "worker-devices.v1.json";
const LIFETIME: Duration = Duration::from_secs(600);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Device {
    environment_id: String,
    name: String,
    registered_at: String,
    token_hash: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ledger {
    schema_version: u8,
    devices: BTreeMap<Uuid, Device>,
}

struct State {
    ledger: Ledger,
    codes: BTreeMap<String, Instant>,
    sessions: BTreeMap<Uuid, watch::Sender<()>>,
}

pub(in crate::worker) struct Registry {
    pub(super) snapshots: super::snapshot::Snapshots,
    lease: Weak<WorkerLease>,
    state: Mutex<State>,
}

fn random<const N: usize>() -> io::Result<String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(crate::encoding::hex(&bytes))
}

fn hash(token: &str) -> String {
    crate::encoding::hex(&Sha256::digest(token.as_bytes()))
}

fn canonical(value: &str) -> bool {
    value
        .parse::<memnive_core::EnvironmentId>()
        .is_ok_and(|id| id.to_string() == value)
}

impl Ledger {
    fn read(paths: &PlatformPaths) -> io::Result<Self> {
        let ledger: Ledger = config::load(&paths.root, FILE)?.unwrap_or_else(|| Ledger {
            schema_version: 1,
            devices: BTreeMap::new(),
        });
        if ledger.schema_version != 1
            || ledger.devices.iter().any(|(id, d)| {
                id.get_version_num() != 7
                    || !config::digest(&d.token_hash)
                    || !canonical(&d.environment_id)
                    || d.name.is_empty()
                    || chrono::DateTime::parse_from_rfc3339(&d.registered_at).is_err()
            })
        {
            return Err(io::Error::other("Invalid worker-devices.v1.json."));
        }
        Ok(ledger)
    }
}

impl config::Settings {
    pub fn device_count(paths: &PlatformPaths) -> io::Result<usize> {
        Ok(Ledger::read(paths)?.devices.len())
    }
}

impl Registry {
    pub(in crate::worker) fn open(lease: &Arc<WorkerLease>) -> io::Result<Self> {
        config::ensure_database_id(&lease.paths)?;
        let ledger = Ledger::read(&lease.paths)?;
        Ok(Self {
            snapshots: super::snapshot::Snapshots::new(&lease.paths)?,
            lease: Arc::downgrade(lease),
            state: Mutex::new(State {
                ledger,
                codes: BTreeMap::new(),
                sessions: BTreeMap::new(),
            }),
        })
    }

    // A blocking registration can outlive the listener. Only a writer may
    // extend ownership of the home past shutdown.
    pub(super) fn writer(&self) -> io::Result<Arc<WorkerLease>> {
        self.lease
            .upgrade()
            .ok_or_else(|| io::Error::other("Worker stopped"))
    }

    pub(in crate::worker) fn admin(&self, method: &str, input: &Value) -> DispatchResult {
        let mut state = self.state.lock().expect("device registry lock");
        match method {
            "admin.remote.code" => {
                let now = Instant::now();
                state.codes.retain(|_, until| *until > now);
                let code = random::<16>().map_err(DispatchError::internal_with_cause)?;
                state.codes.insert(code.clone(), now + LIFETIME);
                let expires = Utc::now() + LIFETIME;
                Ok(
                    json!({"code":code,"expiresAt":expires.to_rfc3339_opts(SecondsFormat::Millis,true)}),
                )
            }
            "admin.remote.devices" => Ok(
                json!({"items":state.ledger.devices.iter().map(|(id,d)|json!({
                "registrationId":id,"environmentId":d.environment_id,"name":d.name,"registeredAt":d.registered_at
            })).collect::<Vec<_>>()}),
            ),
            "admin.remote.revoke" => {
                let id = input["registrationId"]
                    .as_str()
                    .expect("validated registration")
                    .parse::<Uuid>()
                    .expect("validated UUID");
                let mut next = state.ledger.clone();
                if next.devices.remove(&id).is_none() {
                    return Err(DispatchError::new("NOT_FOUND", -32002, "Device not found"));
                }
                let lease = self.writer().map_err(DispatchError::internal_with_cause)?;
                config::save(&lease.paths.root, FILE, &next)
                    .map_err(DispatchError::internal_with_cause)?;
                state.ledger = next;
                // Dropping the only sender wakes every authenticated connection.
                state.sessions.remove(&id);
                Ok(json!({"registrationId":id}))
            }
            _ => Err(DispatchError::internal()),
        }
    }

    pub(in crate::worker) fn disconnect_all(&self) {
        self.state
            .lock()
            .expect("device registry lock")
            .sessions
            .clear();
    }

    pub(super) fn database_id(&self) -> io::Result<Uuid> {
        config::database_id(&self.writer()?.paths)
    }

    pub(super) fn register(
        &self,
        code: &str,
        environment: &Environment,
        now: Instant,
    ) -> io::Result<Admission> {
        let mut state = self.state.lock().expect("device registry lock");
        if !canonical(&environment.id) || !state.codes.get(code).is_some_and(|until| *until > now) {
            return Ok(Admission::Rejected);
        }
        let token = random::<32>()?;
        let id = Uuid::now_v7();
        let mut next = state.ledger.clone();
        next.devices.insert(
            id,
            Device {
                environment_id: environment.id.clone(),
                name: environment.name.clone(),
                registered_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                token_hash: hash(&token),
            },
        );
        let Ok(lease) = self.writer() else {
            return Ok(Admission::Rejected);
        };
        let database_id = config::database_id(&lease.paths)?.to_string();
        config::save(&lease.paths.root, FILE, &next)?;
        state.ledger = next;
        state.codes.remove(code);
        Ok(Admission::Registered {
            registration_id: id.to_string(),
            database_id,
            token,
        })
    }

    pub(super) fn authenticate(
        &self,
        registration: &str,
        token: &str,
        environment: &Environment,
    ) -> Option<watch::Receiver<()>> {
        let id = registration.parse::<Uuid>().ok()?;
        let mut state = self.state.lock().expect("device registry lock");
        let device = state.ledger.devices.get(&id)?;
        if device.token_hash != hash(token) || device.environment_id != environment.id {
            return None;
        }
        Some(
            state
                .sessions
                .entry(id)
                .or_insert_with(|| watch::channel(()).0)
                .subscribe(),
        )
    }
}
