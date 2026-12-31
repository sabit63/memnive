//! Private Worker-to-Worker frames. Credentials never implement Debug.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 3;

// Keep the fingerprint tied to the serde declarations. Semantic changes
// without a change in wire shape require a VERSION bump.
macro_rules! wire {
    ($($item:item)*) => {
        $( $item )*
        pub const CONTRACT: &str = stringify!($($item)*);
    };
}

wire! {
    #[derive(Clone, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Version {
        pub application: String,
        pub relay: u32,
        pub contract: String,
    }

    #[derive(Clone, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Environment {
        pub id: String,
        pub name: String,
        pub os: String,
        pub os_version: String,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
    pub enum Handshake {
        Register { code: String, environment: Environment },
        Worker { registration_id: String, token: String, environment: Environment },
        Snapshot { registration_id: String, token: String, environment: Environment },
        Transfer { registration_id: String, token: String, environment: Environment },
        Authenticate { registration_id: String, token: String, environment: Environment },
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
    pub enum SnapshotRequest {
        Plan,
        Create { id: String },
        Resume { id: String },
        Chunk { id: String, offset: u64 },
        Discard { id: String },
        Inspect,
        Offer { database: String, target: Option<String>, archive: Archive },
        Append { id: String, offset: u64, data: String },
        Restore { id: String },
    }

    #[derive(Clone, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Archive {
        pub bytes: u64,
        pub database_bytes: u64,
        pub sha256: String,
        pub created_at: String,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
    pub enum SnapshotReply {
        Plan { bytes: u64, available: u64 },
        Ready { archive: Archive },
        Chunk { offset: u64, data: String },
        Missing,
        Discarded,
        Destination { target: Option<String>, bytes: u64, available: u64, partial: Option<String> },
        Receiving { id: String, offset: u64 },
        Occupied,
        Changed,
        Busy,
        InsufficientSpace,
        Restored,
        Alive,
        Failed,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
    pub enum CaptureRequest {
        Policy,
        PersonaGeneration { persona_id: String },
        PersonaContext {
            turn: String, identity: String, persona_id: Option<String>, generation: String,
            query: String, budget_ms: u64,
        },
        PersonaPrompt { turn: String, ticket: String, text: String, occurred_at: i64 },
        PersonaReply { turn: String, text: String, occurred_at: i64 },
        PersonaCancel { turn: String },
        Save {
            delivery: String, scope: String, epoch: String, identity: String,
            event: String, index: usize, speaker: String, content: String,
            source: String, occurred_at: i64, time_zone: String, persona_turn: Option<String>,
        },
        Forget {
            deliveries: Vec<String>,
            inputs: std::collections::BTreeMap<String, String>,
        },
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct CaptureScope {
        pub id: String,
        pub name: String,
        pub epoch: String,
        pub allow_capture: bool,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
    pub enum CaptureReply {
        Policy { scopes: Vec<CaptureScope>, persona_generation: Option<String> },
        PersonaGeneration { generation: String },
        PersonaNotFound,
        PersonaContext { context: String, ticket: String },
        NoContext,
        StaleGeneration,
        PersonaStored,
        TargetGone,
        Stored { id: String },
        Forgotten,
        Revoked,
        Invalid,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
    pub enum Admission {
        Registered { registration_id: String, token: String, database_id: String },
        Accepted { database_id: String },
        Rejected,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Hello {
        pub request: Value,
        pub path: Option<String>,
        pub remote: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct TransferFrame {
        pub request: Value,
        pub generation: String,
        pub action: Transfer,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
    pub enum Transfer {
        Inspect,
        Export { after: Option<i64> },
        Environments { ids: Vec<String> },
        Register { environments: Vec<Environment> },
        Import {
            rows: Vec<Row>,
            #[serde(skip_serializing_if = "Option::is_none")]
            destination: Option<UploadDestination>,
        },
        History { rows: Vec<Row>, next: Option<String> },
    }

    #[derive(Clone, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct UploadDestination {
        pub scope_id: String,
        pub allow_generation: bool,
        pub allow_embedding: bool,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub enum ImportOutcome {
        Saved,
        Duplicate,
        Conflict,
        Invalid(String),
    }

    #[derive(Clone, Copy, Default, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct ImportCounts {
        pub saved: usize,
        pub duplicates: usize,
        pub conflicts: usize,
        pub invalid: usize,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
    pub enum TransferReply {
        Ready,
        Projects { revision: i64, projects: Vec<Project> },
        Preview { revision: i64, main: Project, log: Option<Project> },
        Export { page: Page },
        Environments { rows: Vec<Value> },
        Registered,
        Imported { outcomes: Vec<ImportOutcome> },
        Stored { counts: std::collections::BTreeMap<String, ImportCounts> },
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Row {
        pub scope: String,
        pub environment: String,
        pub time_zone: Option<String>,
        pub speaker: Option<String>,
        pub body: String,
        pub occurred_at: Option<i64>,
        pub source_tag: Option<String>,
        pub conversation: Option<String>,
        pub key: String,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Project {
        pub id: String,
        pub name: String,
        pub paths: Vec<String>,
        pub generation: bool,
        pub embedding: bool,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Page {
        pub rows: Vec<Value>,
        pub next: Option<i64>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Operation {
        pub persona_enabled: bool,
        pub request: Value,
        pub time_zone: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
    pub enum Reply {
        Alive,
        Response { value: Value, closed: bool },
    }
}

/// Only operations carried over TCP contribute to compatibility.
pub fn contracts() -> Value {
    let schemas: Vec<_> = crate::methods::PERMISSIONS
        .iter()
        .filter(|row| crate::methods::relay_enabled(row.0))
        .map(|row| crate::contract::wire_schema(row.0))
        .collect();
    // `stringify!` spacing may change between compilers; its tokens do not.
    let frames: String = CONTRACT.split_whitespace().collect();
    serde_json::json!([
        frames,
        crate::contract::wire_schema("system.hello"),
        schemas,
        serde_json::from_str::<Value>(include_str!(
            "../../../contracts/generated/dashboard/admin-request.schema.v1.json"
        ))
        .expect("bundled Dashboard admin request"),
        serde_json::from_str::<Value>(include_str!(
            "../../../contracts/generated/dashboard/admin-response.schema.v1.json"
        ))
        .expect("bundled Dashboard admin response"),
        serde_json::from_str::<Value>(include_str!(
            "../../../contracts/generated/admin-data/environment-row.schema.v1.json"
        ))
        .expect("bundled environment row"),
        serde_json::from_str::<Value>(include_str!(
            "../../../contracts/generated/admin-data/memory-row.schema.v1.json"
        ))
        .expect("bundled memory row"),
        serde_json::from_str::<Value>(crate::contract::CORE_RESULT).expect("bundled result schema"),
        serde_json::from_str::<Value>(crate::contract::ERROR_RESPONSE)
            .expect("bundled error schema")
    ])
}

impl ImportCounts {
    pub fn from_outcomes(outcomes: &[ImportOutcome]) -> Self {
        let mut counts = Self::default();
        for outcome in outcomes {
            match outcome {
                ImportOutcome::Saved => counts.saved += 1,
                ImportOutcome::Duplicate => counts.duplicates += 1,
                ImportOutcome::Conflict => counts.conflicts += 1,
                ImportOutcome::Invalid(_) => counts.invalid += 1,
            }
        }
        counts
    }
}
