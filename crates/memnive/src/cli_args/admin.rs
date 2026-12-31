use super::{Output, Page};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Admin {
    /// Create, inspect and manage Scopes.
    #[command(subcommand)]
    Scope(Scope),
    /// Inspect or retry background generation and Vector work.
    #[command(subcommand)]
    Work(Work),
    /// Show calls, duration and token counts for a Scope or Persona.
    #[command(
        group(clap::ArgGroup::new("usage_target").args(["scope", "persona", "input"]).required(true).multiple(true)),
        after_long_help = "Fields for --input JSON: scopeId or personaId (choose one), period"
    )]
    Usage {
        /// Scope name or ID to show usage for.
        #[arg(long, value_name = "SCOPE", conflicts_with = "persona")]
        scope: Option<String>,
        /// Local Persona ID to show learning usage for.
        #[arg(long, value_name = "PERSONA_ID")]
        persona: Option<String>,
        /// Start of the period.
        #[arg(long, value_name = "DATE")]
        from: Option<String>,
        /// End of the period.
        #[arg(long, value_name = "DATE")]
        to: Option<String>,
        #[command(flatten)]
        request: Input,
    },
    /// Create, inspect, restore and delete backups.
    #[command(subcommand)]
    Backup(Backup),
    /// Export, import or purge scoped data.
    #[command(subcommand)]
    Data(Data),
    /// Inspect, rebuild, rejudge or delete knowledge while keeping memories.
    #[command(subcommand)]
    Knowledge(Knowledge),
}

#[derive(Args)]
pub(crate) struct Input {
    /// Supply the complete Worker input as a JSON object instead of named arguments.
    #[arg(long, value_name = "JSON", hide_short_help = true, value_parser = object)]
    pub input: Option<Value>,
    #[command(flatten)]
    pub output: Output,
}

fn object(text: &str) -> Result<Value, &'static str> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
        .ok_or("Worker input must be a JSON object.")
}

#[derive(Args)]
pub(crate) struct InputConfirm {
    /// Confirm without prompting.
    #[arg(long)]
    pub yes: bool,
    #[command(flatten)]
    pub request: Input,
}

#[derive(Args)]
pub(crate) struct InputChange {
    /// Preview changes without applying them.
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub confirm: InputConfirm,
}

#[derive(Args)]
pub(crate) struct List {
    #[command(flatten)]
    pub page: Page,
    #[command(flatten)]
    pub request: Input,
}

#[derive(Subcommand)]
pub(crate) enum Scope {
    /// Create a knowledge Scope or its paired conversation log.
    #[command(
        after_long_help = "Fields for --input JSON: name or logOf (Scope ID), aliases, paths, allowGeneration, allowEmbedding. Only logOf accepts allowCapture."
    )]
    Create {
        /// Name of the new knowledge Scope.
        #[arg(long, required_unless_present_any = ["log_of", "input"])]
        name: Option<String>,
        /// Create an automatically named log for this knowledge Scope by name or ID.
        /// Capture starts off.
        #[arg(long, value_name = "SCOPE", conflicts_with_all = ["name", "aliases", "paths"])]
        log_of: Option<String>,
        #[command(flatten)]
        aliases: Aliases,
        #[command(flatten)]
        confirm: InputConfirm,
    },
    /// List Scopes, transmission permissions and integration counts.
    #[command(after_long_help = "Fields for --input JSON: limit, cursor")]
    #[command(name = "ls")]
    List(List),
    /// Show a Scope and its transmission permissions.
    #[command(after_long_help = "Fields for --input JSON: scopeId (required)")]
    Show {
        /// Scope name or ID to show.
        #[arg(required_unless_present = "input")]
        scope: Option<String>,
        #[command(flatten)]
        request: Input,
    },
    /// Rename a Scope, replace aliases or local paths, or change capture or provider permissions.
    ///
    /// Revoking permission cannot recall content already sent to a provider.
    #[command(
        after_long_help = "Fields for --input JSON: scopeId (required), name, aliases, paths, allowCapture, allowGeneration, allowEmbedding"
    )]
    Update {
        /// Scope name or ID to update.
        #[arg(required_unless_present = "input")]
        scope: Option<String>,
        /// New name of the Scope.
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        aliases: Aliases,
        /// Allow automatic conversation saving to this log Scope.
        #[arg(long, action = clap::ArgAction::Set, value_name = "BOOL")]
        allow_capture: Option<bool>,
        /// Allow sending records to the selected generation provider.
        #[arg(long, action = clap::ArgAction::Set, value_name = "BOOL")]
        allow_generation: Option<bool>,
        /// Allow sending records to the selected Embedding provider.
        #[arg(long, action = clap::ArgAction::Set, value_name = "BOOL")]
        allow_embedding: Option<bool>,
        #[command(flatten)]
        confirm: InputConfirm,
    },
    /// Delete a Scope, its paired log if present, and their memories.
    ///
    /// Run with --dry-run to review references and the current Scope name.
    /// Type that name to confirm. Use --confirm with --json or without a terminal.
    #[command(
        after_long_help = "Fields for --input JSON: scopeId (required), confirmedName (required). To confirm a previous preview, include both expectedConfigRevision and expectedLogScopeId (null if absent)."
    )]
    Delete {
        /// Scope name or ID to delete.
        #[arg(required_unless_present = "input")]
        scope: Option<String>,
        /// Confirm the current Scope name exactly.
        #[arg(long, value_name = "VALUE")]
        confirm: Option<String>,
        /// Show references and the name to confirm.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        request: Input,
    },
}

#[derive(Args)]
pub(crate) struct Aliases {
    /// JSON array of {kind,value} objects. Supported kinds are gitRemote,
    /// displayName and importLabel.
    #[arg(long, value_name = "JSON")]
    pub aliases: Option<String>,
    /// JSON array of project paths on this device.
    #[arg(long, value_name = "JSON")]
    pub paths: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum Provider {
    /// List providers, selections and API key status.
    ///
    /// KEY shows saved for a stored key, available or missing for a configured
    /// environment variable and none for a provider without a key. Key values
    /// are never printed. Use --json for full settings and credentialState.
    #[command(after_long_help = "Fields for --input JSON: limit, cursor")]
    #[command(name = "ls")]
    List(List),
    #[command(
        about = "Register a generation or HTTP Embedding provider",
        after_long_help = "Examples:\n  memnive provider add --generation --provider-id luna --model gpt-6-luna --yes\n  memnive provider add --vector --provider-id embedding --endpoint http://localhost:8000/v1/embeddings --model-id bge-m3 --dimensions 1024 --max-chars 1500 --yes\n\nKeys saved via --api-key-prompt or --api-key-stdin are stored in plaintext in the private providers.v1.json file.\n\nRun memnive provider select to choose a registered provider. Use memnive admin scope update to allow a Scope to send records."
    )]
    Add(Box<super::ProviderAdd>),
    /// Update only the specified settings of a registered provider.
    ///
    /// Omitted settings are retained. When changing the generation service or
    /// endpoint origin, replace or remove any saved key and specify any custom
    /// credential variable again. Changing the active Vector target removes old Vectors.
    /// Saved keys are stored in plaintext in the private providers.v1.json file.
    /// Use --remove-api-key to switch back to an environment variable.
    #[command(
        after_long_help = "Examples:\n  memnive provider update embedding --max-chars 1500 --dry-run\n  memnive provider update luna --api-key-prompt\n  memnive provider update luna --api-key-stdin --yes < key.txt\n  memnive provider update luna --remove-api-key --yes"
    )]
    Update(Box<super::ProviderUpdate>),
    /// Preview or apply the Worker provider selection.
    ///
    /// Omitted capabilities retain their selection. Use none to clear a selection.
    /// Changing the Vector target removes the old Vectors. Use memnive admin scope update
    /// to allow a Scope to send records.
    #[command(
        after_long_help = "Fields for --input JSON: mode (required), generation (required), vector (required), expectedConfigRevision (required), confirmedPlanHash (required for apply)"
    )]
    Select {
        /// Generation provider ID, or none to clear the selection.
        #[arg(long, value_name = "ID|none", required_unless_present_any = ["vector", "input"])]
        generation: Option<String>,
        /// Vector provider ID, or none to clear the selection.
        #[arg(long, value_name = "ID|none")]
        vector: Option<String>,
        #[command(flatten)]
        change: InputChange,
    },
    /// Send a fixed diagnostic request and show its result.
    #[command(after_long_help = "Fields for --input JSON: providerId (required), configuration")]
    Test {
        /// Provider ID to test.
        #[arg(required_unless_present = "input")]
        provider_id: Option<String>,
        #[command(flatten)]
        request: Input,
    },
    /// Remove a provider after deselecting it.
    #[command(after_long_help = "Fields for --input JSON: providerId (required)")]
    Remove {
        /// Provider ID to remove.
        #[arg(required_unless_present = "input")]
        provider_id: Option<String>,
        #[command(flatten)]
        confirm: InputConfirm,
    },
}

#[derive(Subcommand)]
pub(crate) enum Backup {
    /// Back up the database and all local personas, including their private conversations.
    #[command(
        after_long_help = "Fields for --input JSON: kind (manual), format (local-bundle by default locally, database for a legacy backup)"
    )]
    Create {
        #[command(flatten)]
        confirm: InputConfirm,
    },
    /// List backups.
    #[command(after_long_help = "Fields for --input JSON: limit, cursor")]
    #[command(name = "ls")]
    List(List),
    /// Show one backup.
    #[command(after_long_help = "Fields for --input JSON: backupId (required)")]
    Show {
        /// Backup ID to show.
        #[arg(required_unless_present = "input")]
        backup_id: Option<String>,
        #[command(flatten)]
        request: Input,
    },
    /// Restore a backup. Local bundles replace all personas and their permissions.
    /// Memories forgotten since the backup may return.
    ///
    /// Use --dry-run to review the restore and retype the Backup ID to confirm.
    /// Use --confirm to accept this command's fresh preview without a prompt.
    /// To pin an earlier bundle preview, pass expectedConfigRevision and confirmedManifestDigest via --input.
    /// Use --abandon to abandon an interrupted restore after confirmation; add --yes to skip confirmation.
    #[command(
        mut_arg("yes", |arg| arg.help("Skip the confirmation for --abandon. To restore a backup, use --confirm <BACKUP_ID>")),
        after_long_help = "Fields for --input JSON: backupId (required unless abandon), dryRun (required for preview), confirmedBackupId (required to restore), expectedConfigRevision and confirmedManifestDigest (from a local bundle preview), abandon"
    )]
    Restore {
        /// Backup ID to restore.
        #[arg(required_unless_present_any = ["abandon", "input"])]
        backup_id: Option<String>,
        /// Confirm the Backup ID exactly.
        #[arg(long, value_name = "BACKUP_ID")]
        confirm: Option<String>,
        /// Abandon an interrupted restore.
        #[arg(long, conflicts_with_all = ["backup_id", "dry_run", "confirm"])]
        abandon: bool,
        /// For legacy database backups only, archive all personas and clear their permissions first.
        #[arg(long, conflicts_with = "abandon")]
        discard_personas: bool,
        #[command(flatten)]
        change: InputChange,
    },
    /// Delete a backup.
    #[command(after_long_help = "Fields for --input JSON: backupId (required)")]
    Delete {
        /// Backup ID to delete.
        #[arg(required_unless_present = "input")]
        backup_id: Option<String>,
        #[command(flatten)]
        confirm: InputConfirm,
    },
}

#[derive(Subcommand)]
pub(crate) enum Data {
    /// Export memories and conversation IDs from a Scope as JSONL.
    #[command(
        after_long_help = "Fields for --input JSON: scopeId (required), destination (required)"
    )]
    Export {
        /// Scope name or ID to export.
        #[arg(long, value_name = "SCOPE", required_unless_present = "input")]
        scope: Option<String>,
        /// Destination for the exported JSONL.
        #[arg(long, value_name = "FILE", required_unless_present = "input")]
        output: Option<PathBuf>,
        #[command(flatten)]
        request: Input,
    },
    /// Import Memory JSONL.
    ///
    /// Run memnive admin data import --file memories.jsonl --mapping mapping.json --dry-run to preview the import.
    #[command(
        after_long_help = "Fields for --input JSON: source (required), scopeMappings (required), dryRun"
    )]
    Import {
        /// Source JSONL file.
        #[arg(long, required_unless_present = "input")]
        file: Option<PathBuf>,
        /// JSON file mapping source Scope IDs to destination Scope IDs.
        #[arg(long, value_name = "FILE")]
        mapping: Option<PathBuf>,
        #[command(flatten)]
        change: InputChange,
    },
    /// Clear memories and knowledge from a Scope while keeping the Scope itself.
    ///
    /// For a log Scope, use --from or --to to purge only memories in that period.
    /// Use --dry-run to preview. Type the Scope name or use --confirm to confirm.
    #[command(
        after_long_help = "Fields for --input JSON: scopeId (required), confirmedScopeId (required), dryRun, period (log Scopes only)"
    )]
    Purge {
        /// Scope name or ID to purge.
        #[arg(long, value_name = "SCOPE", required_unless_present = "input")]
        scope: Option<String>,
        /// Include memories at or after this RFC 3339 time (log Scopes only).
        #[arg(long, value_name = "TIME")]
        from: Option<String>,
        /// Include memories before this RFC 3339 time (log Scopes only).
        #[arg(long, value_name = "TIME")]
        to: Option<String>,
        /// Confirm the current Scope name exactly.
        #[arg(long, value_name = "VALUE")]
        confirm: Option<String>,
        /// Preview without deleting data.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        request: Input,
    },
}

#[derive(Subcommand)]
pub(crate) enum Knowledge {
    /// Count outdated conversations and Entities eligible for comparison.
    ///
    /// A session is outdated if the model or extraction prompt has changed.
    /// Defaults to all Scopes. Scopes with both counts zero are omitted. Counts of conversations
    /// are capped at 100 per Scope (more=true means at least 100).
    #[command(
        after_long_help = "Example: memnive admin knowledge outdated --scope project\n\nFields for --input JSON: scopeId (optional)"
    )]
    Outdated {
        /// Limit results to this Scope name or ID.
        #[arg(long)]
        scope: Option<String>,
        #[command(flatten)]
        request: Input,
    },
    /// List session IDs, extraction status and reasons a rebuild is blocked.
    ///
    /// The first page also includes up to 100 outdated sessions. Deduplicate
    /// by ID across pages. Use nextCursor with --cursor to continue.
    #[command(
        after_long_help = "Example: memnive admin knowledge sessions --scope project --limit 20\n\nFields for --input JSON: scopeId (required), limit (1-100, default 50), cursor"
    )]
    Sessions {
        /// Scope name or ID.
        #[arg(long, required_unless_present = "input")]
        scope: Option<String>,
        #[command(flatten)]
        list: List,
    },
    /// Remove selected knowledge and queue regeneration from the original memories.
    ///
    /// Choose --all or repeat --session with IDs from memnive admin knowledge sessions.
    /// Requires an available generation provider and Scope permission. Generation
    /// may incur charges. Preview with --dry-run, then confirm or use --yes.
    #[command(
        after_long_help = "Examples:\n  memnive admin knowledge rebuild --scope project --all --dry-run\n  memnive admin knowledge rebuild --scope project --session <ID> --yes"
    )]
    #[command(group(clap::ArgGroup::new("target").args(["all","session"]).required(true)))]
    Rebuild {
        /// Scope name or ID.
        #[arg(long)]
        scope: String,
        /// Rebuild every session in the Scope.
        #[arg(long)]
        all: bool,
        /// Session ID from knowledge sessions. Repeat for up to 100 IDs.
        #[arg(long, value_name = "ID")]
        session: Vec<String>,
        #[command(flatten)]
        change: super::Change,
    },
    /// Queue Entity comparisons again for a Scope, including failed comparisons.
    ///
    /// Existing profiles stay visible. Comparisons require both generation and
    /// Embedding providers and Scope permissions. Check admin work status for progress.
    /// Preview the Entity count with --dry-run. Confirm interactively or pass
    /// --yes to proceed. Comparisons may incur provider charges.
    #[command(
        after_long_help = "Example: memnive admin knowledge rejudge --scope project --dry-run"
    )]
    Rejudge {
        /// Scope name or ID.
        #[arg(long)]
        scope: String,
        #[command(flatten)]
        change: super::Change,
    },
    /// Delete the knowledge of a Scope, keep its memories and turn generation off for it.
    ///
    /// Allowing generation again makes the knowledge again from the memories.
    /// Type the Scope name or use --confirm to confirm.
    #[command(after_long_help = "Fields for --input JSON: scopeId (required)")]
    Delete {
        /// Scope name or ID to delete knowledge from.
        #[arg(long, value_name = "SCOPE", required_unless_present = "input")]
        scope: Option<String>,
        /// Confirm the current Scope name exactly.
        #[arg(long, value_name = "VALUE")]
        confirm: Option<String>,
        #[command(flatten)]
        request: Input,
    },
}

#[derive(Subcommand)]
pub(crate) enum History {
    /// List importable history by working directory. Use --json for suggested Scopes and group keys.
    ///
    /// Run memnive history scan --codex-root sessions to scan a local sessions directory.
    #[command(
        after_long_help = "Fields for --input JSON: version (required), sources, directory, roots"
    )]
    Scan {
        #[command(flatten)]
        filters: HistoryFilters,
        #[command(flatten)]
        request: Input,
    },
    #[command(
        after_long_help = "Fields for --input JSON: version (required), sources, directory, roots, mappings (required), expectedConfigRevision (required)"
    )]
    Import(HistoryImport),
}

#[derive(Args, Default)]
pub(crate) struct HistoryFilters {
    /// Limit the scan to these comma-separated history sources (codex, claude-code, agy).
    #[arg(long, value_delimiter = ',', value_parser = ["codex", "claude-code", "agy"], value_name = "SOURCE,...")]
    pub sources: Vec<String>,
    /// Include this working directory and descendants that inherit its settings.
    #[arg(long, value_name = "DIR")]
    pub directory: Option<PathBuf>,
    /// Root of the Codex session history to scan.
    #[arg(long, value_name = "DIR")]
    pub codex_root: Option<PathBuf>,
    /// Root of the Claude Code projects to scan.
    #[arg(long, value_name = "DIR")]
    pub claude_code_root: Option<PathBuf>,
    /// Root of the Antigravity CLI history to scan.
    #[arg(long, value_name = "DIR")]
    pub agy_root: Option<PathBuf>,
}

#[derive(Args)]
/// Review suggested destination Scopes by directory and confirm the import.
///
/// In scripts, use group keys from history scan and a JSON object of Scope IDs
/// or null for skipped groups. Confirm with --yes.
/// Interrupt the command to cancel. Repeating imports skips duplicates.
pub(crate) struct HistoryImport {
    #[command(flatten)]
    pub filters: HistoryFilters,
    /// JSON object mapping history group keys to Scope IDs or null.
    #[arg(long, value_name = "JSON")]
    pub mappings: Option<String>,
    #[command(flatten)]
    pub confirm: InputConfirm,
}

#[derive(Subcommand)]
pub(crate) enum Work {
    /// Show pending, running and blocked generation and Vector work.
    #[command(after_long_help = "Fields for --input JSON: scopeId")]
    Status {
        /// Scope name or ID to filter work by.
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        #[command(flatten)]
        request: Input,
    },
    /// Clear failures so the Worker can retry background work.
    ///
    /// Use --kind llm with --scope and --stage to retry generation.
    /// Use --kind vector with --target-id or --selected to retry Vector work across all Scopes.
    #[command(
        after_long_help = "Fields for --input JSON: kind (required), scopeId (required for llm), stage (required for llm), targetId (optional for vector, defaults to selected provider), confirmAllScopes (required for vector)"
    )]
    Retry {
        /// Kind of background work to retry.
        #[arg(
            long,
            conflicts_with = "input",
            value_enum,
            required_unless_present = "input"
        )]
        kind: Option<WorkKind>,
        /// Scope name or ID for the generation retry.
        #[arg(long, conflicts_with = "input", value_name = "SCOPE")]
        scope: Option<String>,
        /// Generation stage to retry.
        #[arg(long, conflicts_with = "input", value_enum)]
        stage: Option<Stage>,
        /// Vector target ID to retry across all Scopes.
        #[arg(long, conflicts_with = "input", value_name = "ID")]
        target_id: Option<String>,
        /// Retry the currently selected Vector provider's target across all Scopes.
        #[arg(long, conflicts_with_all = ["target_id", "scope", "stage", "input"])]
        selected: bool,
        #[command(flatten)]
        confirm: InputConfirm,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum WorkKind {
    Llm,
    Vector,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Stage {
    Plan,
    Contents,
    Entity,
    Claim,
}
