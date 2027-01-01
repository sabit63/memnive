use clap::{
    Args, CommandFactory, Parser, Subcommand, ValueEnum, builder::TypedValueParser,
    error::ErrorKind,
};
pub(super) use memnive::host_setup::Agent;
use memnive::platform::{
    PlatformPaths,
    persona::{PersonaSelection, connection_selection},
};
use std::{ffi::OsString, path::PathBuf, time::Duration};

pub(super) mod admin;
pub(super) use admin::{
    Admin, Backup, Data, History, HistoryImport, Knowledge, Provider, Scope, Work,
};

#[derive(Parser)]
#[command(
    name = "memnive",
    bin_name = "memnive",
    version,
    verbatim_doc_comment,
    disable_help_subcommand = true,
    defer(grouped_help),
    disable_version_flag = true,
    after_help = "Automation commands: serve, completion. Run memnive help <command> for details."
)]
/// Set up and use local memory for agents.
///
/// Example commands
///   memnive install
///   memnive init
///   memnive status
///   memnive dashboard
pub(super) struct Cli {
    /// Use an absolute home path. Defaults to HOME (USERPROFILE on Windows).
    #[arg(long, global = true, help_heading = "Global Options", value_name = "PATH", value_parser = clap::builder::PathBufValueParser::new().try_map(home_path))]
    pub home: Option<PathBuf>,
    /// Print version.
    #[arg(long = "version", action = clap::ArgAction::Version)]
    _version: Option<bool>,
    #[command(subcommand)]
    pub command: Command,
}

/// clap supports one heading for all subcommands. Group the root listing using
/// the same command definitions that parse arguments and generate completion.
fn grouped_help(command: clap::Command) -> clap::Command {
    use std::fmt::Write;

    let mut template =
        String::from("{before-help}{about-with-newline}\n{usage-heading} {usage}\n\n");
    for (heading, names) in [
        ("Setup", &["install", "init", "uninit", "uninstall"][..]),
        ("Daily use", &["status", "dashboard", "tool"]),
        (
            "Settings and history",
            &["connect", "provider", "config", "history", "persona"],
        ),
        (
            "Maintenance",
            &["worker", "remote", "update", "admin", "help"],
        ),
    ] {
        writeln!(template, "{heading}:").unwrap();
        for name in names {
            let child = command.find_subcommand(name).expect("listed subcommand");
            let about = child.get_about().expect("listed subcommand description");
            writeln!(template, "  {name:9}  {about}").unwrap();
        }
        template.push('\n');
    }
    let options = clap::Command::new("memnive")
        .version(env!("CARGO_PKG_VERSION"))
        .disable_version_flag(true)
        .args(command.get_arguments().cloned())
        .help_template("{all-args}")
        .render_help();
    template.push_str(options.to_string().trim_end());
    template.push_str("{after-help}");
    command.help_template(template)
}

fn home_path(home: PathBuf) -> Result<PathBuf, std::io::Error> {
    PlatformPaths::validate_home(&home)?;
    Ok(home)
}

#[derive(Subcommand)]
pub(super) enum Command {
    #[command(flatten)]
    Setup(Setup),
    Update(Update),
    Config(Config),
    #[command(subcommand, about = "Register and manage generation and HTTP Embedding providers", mut_subcommands = admin_input_conflicts)]
    Provider(Provider),
    #[command(hide = true)]
    Serve(Serve),
    /// List or call memory tools using JSON
    ///
    /// Starts the Worker if it is stopped. Results and errors are printed as one JSON object.
    /// Scope flags or environment variables replace the entire directory grant.
    /// Persona selection is independent of work permissions.
    #[command(subcommand)]
    Tool(Tool),
    Status(Status),
    Dashboard(Dashboard),
    /// Manage registered Agent integrations
    ///
    /// Run memnive init in a directory to choose permissions and a capture destination.
    /// Use print-config to get just the MCP configuration for manual setup.
    ///
    /// Example commands
    ///   memnive install --agent codex
    ///   memnive install --agent claude-code
    ///   memnive connect print-config generic
    ///   memnive connect ls
    ///   memnive connect test codex
    #[command(subcommand, verbatim_doc_comment)]
    Connect(Connect),
    /// Manage the Worker, read logs, or clear the query Vector cache.
    #[command(subcommand)]
    Worker(Worker),
    /// Share a Worker or connect to an upstream Worker.
    #[command(subcommand)]
    Remote(Remote),
    /// Run advanced administration commands.
    #[command(subcommand, mut_subcommands = admin_input_conflicts)]
    Admin(Admin),
    /// Scan and import Codex, Claude Code, and Antigravity CLI session history.
    #[command(subcommand, mut_subcommands = admin_input_conflicts)]
    History(History),
    /// Print shell completion definitions.
    ///
    /// Review or save the script before loading it in your shell.
    /// Run memnive completion zsh to print the Zsh script.
    #[command(hide = true)]
    Completion {
        /// Shell to generate completions for.
        shell: CompletionShell,
    },
    /// Print help for this program or a command path.
    Help {
        /// Command path to show help for.
        #[arg(value_name = "COMMAND")]
        commands: Vec<String>,
    },
    #[command(name = "__hook", hide = true)]
    Hook(Hook),
    #[command(name = "__remote", hide = true)]
    DashboardRemote {
        #[arg(value_parser = ["offline", "online", "leave", "serve", "unserve", "join", "download", "memories", "database"])]
        operation: String,
        #[arg(long)]
        port: Option<std::num::NonZeroU16>,
        #[arg(long)]
        expected: Option<String>,
    },
    #[command(name = "__worker", hide = true)]
    RunWorker(WorkerProcess),
    #[cfg(unix)]
    #[command(name = "__launch-worker", hide = true)]
    LaunchWorker(WorkerProcess),
    #[command(name = "__install-runtime", hide = true)]
    InstallRuntime(RuntimeRelease),
    #[command(name = "__uninstall", hide = true)]
    UninstallHandoff(UninstallHandoff),
    #[command(name = "__probe", hide = true)]
    Probe,
}

#[derive(Subcommand)]
pub(super) enum Remote {
    /// Listen on all interfaces over plaintext TCP. Use only on a trusted network or VPN.
    Serve {
        #[arg(long, required_unless_present = "off", conflicts_with = "off")]
        port: Option<std::num::NonZeroU16>,
        /// Stop listening and return to standalone mode.
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Issue a single-use registration code valid for ten minutes.
    Code(Output),
    /// List registered devices.
    Devices(Output),
    /// Disconnect a registered device and revoke its credentials.
    Revoke {
        id: String,
        #[command(flatten)]
        output: Output,
    },
    /// Register with an upstream Worker over plaintext TCP.
    Join {
        #[arg(long)]
        host: String,
        #[arg(long)]
        port: std::num::NonZeroU16,
        /// Read the registration code from standard input.
        #[arg(long)]
        code_stdin: bool,
        #[command(flatten)]
        online: Online,
    },
    /// Use the registered upstream Worker.
    Online(Online),
    /// Use the local database without removing the registration.
    Offline(Offline),
    /// Disconnect from the upstream Worker and return to standalone mode.
    Leave {
        /// Discard captures and forget requests that were not delivered upstream.
        #[arg(long)]
        discard_pending: bool,
        #[command(flatten)]
        confirm: Confirm,
    },
}

#[derive(Args)]
pub(super) struct Online {
    /// Upload local memories missing from the transfer history.
    #[arg(long, conflicts_with = "no_upload")]
    pub upload: bool,
    /// Map a local Scope to an upstream Scope by name or ID, or create a new pair.
    #[arg(
        long,
        requires = "upload",
        conflicts_with = "no_upload",
        value_name = "LOCAL=UPSTREAM|new"
    )]
    pub map: Vec<String>,
    /// Restore the entire local database on an empty upstream Worker.
    #[arg(long, conflicts_with_all = ["upload", "no_upload", "map"])]
    pub upload_database: bool,
    /// Keep local memories here without uploading them.
    #[arg(long)]
    pub no_upload: bool,
    #[command(flatten)]
    pub confirm: Confirm,
}

#[derive(Args)]
pub(super) struct Offline {
    /// Replace the local database and Scope permissions with an upstream snapshot.
    #[arg(long, conflicts_with_all = ["no_download","keep_pending"])]
    pub download: bool,
    /// Keep the current local database without downloading a copy.
    #[arg(long)]
    pub no_download: bool,
    /// Keep undelivered requests for the next online session.
    #[arg(long)]
    pub keep_pending: bool,
    #[command(flatten)]
    pub confirm: Confirm,
}

/// A complete Worker input can still be confirmed, previewed or formatted by the CLI.
fn admin_input_conflicts(command: clap::Command) -> clap::Command {
    if command.has_subcommands() {
        return command.mut_subcommands(admin_input_conflicts);
    }
    if !command.get_arguments().any(|arg| arg.get_id() == "input") {
        return command;
    }
    let fields: Vec<_> = command
        .get_arguments()
        .map(clap::Arg::get_id)
        .filter(|id| {
            !matches!(
                id.as_str(),
                "input" | "json" | "yes" | "dry_run" | "confirm"
            )
        })
        .cloned()
        .collect();
    command.mut_arg("input", |arg| arg.conflicts_with_all(fields))
}

#[derive(Args, Clone, Copy)]
pub(super) struct Output {
    /// Show machine-readable results.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Copy)]
pub(super) struct Confirm {
    /// Confirm without prompting.
    #[arg(long)]
    pub yes: bool,
    /// Show machine-readable results and never prompt.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Copy)]
pub(super) struct Change {
    /// Preview changes without applying them.
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub confirm: Confirm,
}

#[derive(Args)]
/// Update Memnive from GitHub Releases or a local checkout.
pub(super) struct Update {
    /// Release to install. Defaults to the latest stable release.
    #[arg(group = "update_action")]
    pub version: Option<String>,
    /// Rebuild a trusted checkout without pulling changes. Defaults to the current slot's checkout.
    #[arg(long, group = "update_action", value_name = "DIR", num_args = 0..=1,
        value_parser = clap::builder::PathBufValueParser::new().try_map(checkout_path))]
    pub local: Option<Option<PathBuf>>,
    /// Check for a release, including a switch from a local build of the same version.
    #[arg(long, group = "update_action")]
    pub check: bool,
    /// Activate the previous runtime.
    #[arg(long, group = "update_action")]
    pub rollback: bool,
    /// Recover an interrupted runtime change.
    #[arg(long, group = "update_action")]
    pub recover: bool,
    #[command(flatten)]
    pub change: Change,
}

fn checkout_path(path: PathBuf) -> Result<PathBuf, &'static str> {
    if path
        .to_str()
        .and_then(memnive::release::normalize_version)
        .is_some()
    {
        return Err(
            "Cannot combine --local with a release version. Use ./DIR for a directory named like a version.",
        );
    }
    Ok(path)
}

#[derive(Args)]
pub(super) struct Page {
    /// Maximum number of results.
    #[arg(long, value_name = "COUNT")]
    pub limit: Option<u64>,
    /// Continue from a cursor returned by the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum Capture {
    On,
    Off,
}

#[derive(Subcommand)]
pub(super) enum Setup {
    Install(Install),
    Init(Init),
    /// Stop memory use here and keep saved memories.
    ///
    /// Applies to sessions started here and in inheriting descendants after the host
    /// reconnects. The stop persists even when a parent is configured. Independently
    /// initialized children and common Agent connections are kept. Run memnive init to resume.
    Uninit(Change),
    Uninstall(Uninstall),
    /// Manage the persona shared across directories
    #[command(subcommand)]
    Persona(Persona),
}

#[derive(Subcommand)]
pub(super) enum Persona {
    /// Create a persona or resume with the original seed, backgrounds and icon.
    Create {
        persona: String,
        #[arg(long, value_name = "FILE", required_unless_present = "from_template")]
        seed: Option<PathBuf>,
        /// Restore the original seed and shared backgrounds from a persona export.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["seed", "backgrounds"])]
        from_template: Option<PathBuf>,
        /// JSON array of backgrounds. Omit partner_id for shared material or use memnive-user.
        #[arg(long, value_name = "FILE")]
        backgrounds: Option<PathBuf>,
        /// Still PNG, JPEG or WebP file up to 3 MiB.
        #[arg(long, value_name = "FILE")]
        icon: Option<PathBuf>,
        #[command(flatten)]
        change: Change,
    },
    /// Fork selected memories into an independent local persona with an edited seed.
    Fork(Box<ForkArgs>),
    /// Read one page of local source material for a fork review.
    ForkSource {
        persona: String,
        #[arg(value_parser = ["notes", "backgrounds", "conversations"])]
        kind: String,
        #[arg(long)]
        cursor: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Read or change learning guidance for the active persona or a named persona.
    #[command(subcommand)]
    Direction(Direction),
    /// Replace or clear a local persona's icon.
    #[command(subcommand)]
    Icon(Icon),
    /// List beliefs or delete a learned belief and its dependents.
    #[command(subcommand)]
    Belief(Belief),
    /// Archive one persona and remove its private scopes, pending turns and settings.
    Delete {
        #[arg(value_name = "ID")]
        persona: String,
        #[command(flatten)]
        change: Change,
    },
    /// Save the original seed and shared backgrounds to a new private file.
    Export {
        persona: String,
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
        #[command(flatten)]
        change: Change,
    },
    /// Show the seed and background count. Preview matching excerpts in a new session.
    Inspect {
        persona: String,
        /// Apply Hook relevance filters.
        #[arg(long)]
        hook: bool,
        /// Simulate a slim Hook turn after an empty-query full turn.
        #[arg(long, conflicts_with = "prior_query")]
        follow_up: bool,
        /// Replay a prior Hook query in order (repeat up to 20 times).
        #[arg(long, value_name = "TEXT")]
        prior_query: Vec<String>,
        /// Prefer conversations from this directory in Hook mode.
        #[arg(long, value_name = "PATH")]
        directory: Option<PathBuf>,
        #[arg(long)]
        query: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Print the persona text that Hooks supply, without quoted records. Defaults to the persona in use here.
    Context {
        persona: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// List persona IDs, seed names, learning, embedding, work boundary and availability.
    #[command(visible_alias = "ls")]
    List(Output),
    /// Inspect pending saves and incomplete personas or discard one reviewed category.
    Recover {
        /// Quarantine the pending remote save. Its link to a later forget may be lost.
        #[arg(long, conflicts_with = "targeted_recovery")]
        discard_remote_save: bool,
        /// Remove pending turns whose persona is missing or incomplete.
        #[arg(long, group = "targeted_recovery")]
        discard_undeliverable: bool,
        /// Archive incomplete persona directories and delete their private memory scopes.
        #[arg(long, group = "targeted_recovery")]
        discard_incomplete: bool,
        /// Limit discarded turns or incomplete creations to one persona.
        #[arg(long, requires = "targeted_recovery", value_name = "ID")]
        persona: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Show the selection here (including MEMNIVE_PERSONA) and explicit integration overrides.
    Status(Output),
    /// Use an existing persona across directories, except where memory is stopped.
    /// With --directory, use it in that directory and below instead of the home default.
    /// This replaces the selection at that level. Run memnive persona status to
    /// check for overrides and memnive status to check each Agent in this directory.
    /// All directories using this persona share its conversation history.
    Use {
        #[arg(required_unless_present = "inherit")]
        persona: Option<String>,
        /// Same as persona unset --directory. Restore the nearest parent selection or home default.
        #[arg(long, conflicts_with = "persona", requires = "directory")]
        inherit: bool,
        /// Select for this directory and below (defaults to the current directory).
        #[arg(long, num_args = 0..=1, default_missing_value = ".", value_name = "PATH")]
        directory: Option<PathBuf>,
        #[command(flatten)]
        change: Change,
    },
    /// Remove a directory selection to inherit the nearest parent selection or home default.
    Unset {
        /// Remove the selection here or at PATH, including an Off setting.
        #[arg(long, num_args = 0..=1, default_missing_value = ".", value_name = "PATH")]
        directory: PathBuf,
        #[command(flatten)]
        change: Change,
    },
    /// Manage learning for this persona across all directories.
    #[command(subcommand)]
    Learning(Learning),
    /// Manage semantic background search for this persona across all directories.
    #[command(subcommand)]
    Embedding(Embedding),
    /// Limit persona influence to wording during technical work in all directories.
    #[command(subcommand)]
    WorkBoundary(WorkBoundary),
    /// Clear the home default. Explicit integration and connection selections still apply.
    /// With --directory, use no persona in that directory and below instead.
    Off {
        #[command(flatten)]
        change: Change,
        /// Use no persona in this directory and below (defaults to the current directory).
        #[arg(long, num_args = 0..=1, default_missing_value = ".", value_name = "PATH")]
        directory: Option<PathBuf>,
    },
}

#[derive(Args)]
pub(super) struct ForkArgs {
    pub source: String,
    pub new_id: String,
    /// Edited seed JSON.
    #[arg(long, value_name = "FILE")]
    pub seed: PathBuf,
    /// Copy the source persona's current icon.
    #[arg(long)]
    pub copy_icon: bool,
    /// Source notes in save order. Use all, none or comma-separated input IDs.
    #[arg(long, visible_alias = "copy-notes", default_value = "none")]
    pub notes: String,
    /// Source backgrounds with their original visibility. Use all, none or comma-separated input IDs.
    #[arg(long, visible_alias = "copy-backgrounds", default_value = "none")]
    pub backgrounds: String,
    #[arg(long, value_parser = ["new-seed", "effective", "none"], default_value = "effective")]
    pub direction_policy: String,
    /// JSON array of note strings or objects with text and optional occurred_at.
    #[arg(long, value_name = "FILE")]
    pub additional_notes: Option<PathBuf>,
    /// JSON array of backgrounds. Omit partner_id for private material.
    #[arg(long, value_name = "FILE")]
    pub additional_backgrounds: Option<PathBuf>,
    /// Allow explicitly global additions to appear in persona export.
    #[arg(long)]
    pub allow_global_additional_backgrounds: bool,
    /// Include the technical work instruction.
    #[arg(long)]
    pub work_boundary: bool,
    /// Apply only the snapshot reviewed in a separate dry run.
    #[arg(long, requires_all = ["expected_snapshot_digest", "yes"], conflicts_with = "dry_run")]
    pub expected_source_generation: Option<String>,
    #[arg(long, requires = "expected_source_generation")]
    pub expected_snapshot_digest: Option<String>,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Args)]
pub(super) struct DirectionTarget {
    /// Defaults to the persona active here.
    #[arg(long, value_name = "ID")]
    pub persona: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args)]
pub(super) struct DirectionChange {
    #[command(flatten)]
    pub target: DirectionTarget,
    /// Require this state version from direction show. Defaults to the current version.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(..=9_007_199_254_740_991))]
    pub version: Option<u64>,
}

#[derive(Subcommand)]
pub(super) enum Direction {
    /// Show the effective direction and the version for a subsequent update.
    Show(DirectionTarget),
    /// Override the direction with up to 2,000 Unicode characters.
    Set {
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
        #[command(flatten)]
        change: DirectionChange,
    },
    /// Suppress the direction even when one is present in the seed.
    Clear(DirectionChange),
    /// Follow the original seed direction again.
    Reset(DirectionChange),
}

#[derive(Subcommand)]
pub(super) enum Icon {
    /// Set a still PNG, JPEG or WebP file up to 3 MiB.
    Set {
        persona: String,
        file: PathBuf,
        #[command(flatten)]
        change: Change,
    },
    /// Remove the current icon.
    Clear(PersonaChange),
}

#[derive(Args)]
pub(super) struct PersonaChange {
    pub persona: String,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Subcommand)]
pub(super) enum Embedding {
    /// Allow sending backgrounds and semantic search queries to the selected Vector provider.
    On(PersonaChange),
    /// Stop sending backgrounds and queries for this persona.
    Off(PersonaChange),
    /// Show permission, the destination and background embedding counts.
    Status {
        persona: String,
        #[command(flatten)]
        output: Output,
    },
}

#[derive(Subcommand)]
pub(super) enum WorkBoundary {
    /// Add the technical work instruction to full and follow-up turns.
    On(PersonaChange),
    /// Stop adding the instruction. Start a new conversation to clear earlier instructions.
    Off(PersonaChange),
    /// Show whether the technical work instruction is enabled.
    Status {
        persona: String,
        #[command(flatten)]
        output: Output,
    },
}

#[derive(Subcommand)]
pub(super) enum Belief {
    /// Show belief IDs, statements, status, scope and seed protection.
    #[command(visible_alias = "ls")]
    List {
        persona: String,
        #[command(flatten)]
        output: Output,
    },
    /// Delete a learned belief and all dependent beliefs. Keep the original conversations.
    Delete {
        persona: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..=9_007_199_254_740_991))]
        belief_id: i64,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(super) enum Learning {
    /// Send conversations and thoughts to the selected generation model.
    On(PersonaChange),
    /// Stop learning and release old conversation text waiting for reflection.
    Off(PersonaChange),
    /// Show the model, pending utterances and any reason learning stopped.
    Status {
        persona: String,
        #[command(flatten)]
        output: Output,
    },
    /// Clear learning failures without bypassing quiet time or authentication.
    Retry(PersonaChange),
}

const INSTALL_COMPONENTS: &str = "Components:
Skills adds memnive-recall, memnive-resume, memnive-save, memnive-forget, memnive-compact, memnive-create-persona and memnive-fork-persona, which run when you invoke them by name.

For Claude Code, include permissions to allow memory_read without a prompt.
memory_write and memory_forget still require confirmation each time.
Claude Code matches mcp__memnive__memory_read by server and tool name.
It also applies to memnive servers in project or local scope.
Claude Code asks for approval before using a project-scoped MCP server.
Remove it with memnive connect update claude-code --remove-component permissions.";

#[derive(Args)]
#[command(after_long_help = INSTALL_COMPONENTS)]
/// Set up local storage and common Agent integration.
///
/// Respects CODEX_HOME and CLAUDE_CONFIG_DIR and preserves unrelated settings.
/// Run memnive init in a directory to enable memories there.
/// With --agent, --persona or --no-persona replaces that Agent's saved
/// persona override. Use --inherit-persona to remove it. Omit all three
/// to keep the current choice. Check it with memnive status.
/// When installing with --agent and --json, add --yes to confirm.
pub(super) struct Install {
    /// Remember an absolute parent for .memnive data. Agent settings stay under the user home.
    #[arg(long, value_name = "PATH", conflicts_with = "refresh", value_parser = clap::builder::PathBufValueParser::new().try_map(home_path))]
    pub data_home: Option<PathBuf>,
    #[command(flatten)]
    pub selection: PersonaArgs,
    /// Clear this Agent's saved persona override and inherit the current selection.
    #[arg(long, requires = "agent", conflicts_with_all = ["persona", "no_persona"])]
    pub inherit_persona: bool,
    /// Select the user-level integration for this Agent.
    #[arg(long, value_enum)]
    pub agent: Option<Agent>,
    #[arg(
        long,
        value_name = "LIST",
        help = "Comma-separated components to install.
Codex and Claude Code default to mcp,hook,instructions,skills.
Gemini defaults to mcp,hook,instructions. Agy defaults to mcp,hook,skills"
    )]
    pub components: Option<String>,
    /// Refresh the components that are already installed.
    #[arg(long, hide = true, conflicts_with_all = ["components", "yes"])]
    pub refresh: bool,
    /// Show changes without starting the Worker or writing files.
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub confirm: Confirm,
}

#[derive(Args)]
/// Set the memory Scope and paired conversation log for this directory.
///
/// Requires a registered user MCP connection. Init writes directory permissions
/// to .codex/config.toml for Codex and directories.v1.json in the data directory for
/// Claude Code, Gemini CLI, and Antigravity CLI.
///
/// Either --read-scopes or --write-scopes replaces the additional read list
/// with the union of both lists. Include every extra Scope you want to keep.
/// --write-scopes replaces the additional write list. If omitted, only previous
/// writes that remain readable are kept. Check the result with memnive status.
///
/// Work capture saves user messages and final Agent responses to the paired log.
/// Gemini CLI responses also include remarks between tool calls.
/// For an existing log, use admin scope update <log> --allow-capture true|false.
/// Use --yes to apply with --json.
pub(super) struct Init {
    #[command(flatten)]
    pub access: InitAccess,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Args)]
pub(super) struct InitAccess {
    /// Save memories to this Scope. Create it if needed.
    #[arg(long, value_name = "NAME")]
    pub scope_name: Option<String>,
    /// Read these Scopes and their logs. Replaces extra reads together with --write-scopes (comma-separated).
    #[arg(long, value_name = "NAMES")]
    pub read_scopes: Option<String>,
    /// Replace extra writes and rebuild extra reads together with --read-scopes (comma-separated).
    #[arg(long, value_name = "NAMES")]
    pub write_scopes: Option<String>,
    /// Allow generation for a newly created knowledge Scope.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub allow_generation: Option<bool>,
    /// Allow embedding for newly created Scopes.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub allow_embedding: Option<bool>,
    /// Disable work Scope writes and automatic work logging. An active persona can
    /// still save conversations and notes. Use memnive uninit to stop both here
    /// or --no-persona on the integration or connection to disable its persona.
    #[arg(long, conflicts_with = "write_scopes")]
    pub read_only: bool,
    /// Enable automatic saving for a new log Scope (default on).
    #[arg(long, value_enum, conflicts_with = "read_only")]
    pub capture: Option<Capture>,
}

#[derive(Args)]
/// Stop the Worker and uninstall Memnive.
///
/// Removes recorded Agent integrations, Codex directory blocks and Hook trust,
/// the installed command and the release runtime. If normal shutdown fails, the
/// verified Worker is force-stopped before removal.
///
/// Interactive uninstall defaults to Cancel. Choose whether to keep or delete data.
/// Use --yes to keep data or --purge --yes to delete it without prompting.
///
/// A dry run lists project settings paths. Local source checkouts and settings
/// outside Memnive-owned blocks are kept. If claude is missing, uninstall removes
/// managed Hooks, instructions, permissions and skills. Remove the remaining MCP entry with
/// claude mcp remove memnive --scope user. Integration cleanup failures are warnings.
pub(super) struct Uninstall {
    /// Permanently delete settings, DB, keys, backups, logs and integration records
    /// in the data directory without creating a backup.
    #[arg(long)]
    pub purge: bool,
    /// Show removal paths without stopping the Worker or deleting files.
    #[arg(long)]
    pub dry_run: bool,
    /// Confirm removal without prompting.
    #[arg(long)]
    pub yes: bool,
    /// Show machine-readable results and never prompt.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub(super) struct UninstallHandoff {
    #[command(flatten)]
    pub uninstall: Uninstall,
    #[arg(long)]
    pub review: String,
}

#[derive(Args)]
#[command(verbatim_doc_comment)]
/// List or change Worker settings
///
/// Manage generation and HTTP Embedding providers with memnive provider.
pub(super) struct Config {
    #[command(subcommand)]
    pub action: ConfigCommand,
}

#[derive(Args)]
pub(crate) struct ProviderAdd {
    #[command(flatten)]
    pub kind: ProviderKind,
    #[command(flatten)]
    pub registration: ProviderRegistration,
    #[command(flatten)]
    pub key: KeyInput,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Args)]
#[group(id = "provider_kind", multiple = false)]
pub(super) struct ProviderKind {
    /// Register a generation provider.
    #[arg(long)]
    pub generation: bool,
    /// Register an HTTP Embedding provider for Vector.
    #[arg(long)]
    pub vector: bool,
}

#[derive(Args, Default)]
pub(super) struct ProviderRegistration {
    /// Identifier for the provider.
    #[arg(long, value_name = "ID")]
    pub provider_id: Option<String>,
    #[command(flatten)]
    pub settings: ProviderSettings,
}

#[derive(Args)]
pub(crate) struct ProviderUpdate {
    /// Registered Provider ID from memnive provider ls.
    pub id: String,
    #[command(flatten)]
    pub settings: ProviderSettings,
    #[command(flatten)]
    pub key: KeyInput,
    /// Delete the saved key. The environment variable, if configured, takes effect.
    #[arg(long, conflicts_with_all = ["api_key_prompt", "api_key_stdin"])]
    pub remove_api_key: bool,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Args)]
pub(crate) struct KeyInput {
    /// Save a key from a masked terminal prompt. Saved keys take precedence over environment variables.
    #[arg(long, conflicts_with_all = ["api_key_stdin", "json"])]
    pub api_key_prompt: bool,
    /// Save one API key from standard input (one line, no spaces). Use --yes to apply.
    #[arg(long)]
    pub api_key_stdin: bool,
}

#[derive(Args, Default)]
pub(super) struct ProviderSettings {
    /// Generation model (gpt-6-luna or claude-haiku-5-5).
    #[arg(long)]
    pub model: Option<String>,
    /// HTTP Embedding endpoint URL.
    #[arg(long, value_name = "URL")]
    pub endpoint: Option<String>,
    /// Embedding model ID.
    #[arg(long, value_name = "ID")]
    pub model_id: Option<String>,
    /// Embedding vector dimensions (1–8192).
    #[arg(long, value_name = "N")]
    pub dimensions: Option<String>,
    /// Maximum characters per Embedding input.
    #[arg(long, value_name = "N")]
    pub max_chars: Option<String>,
    /// Embedding request timeout in seconds (1–1800).
    #[arg(long, value_name = "SECONDS")]
    pub timeout_seconds: Option<String>,
    /// Maximum texts per Embedding call (1–64, default 8).
    #[arg(long, value_name = "N")]
    pub texts_per_call: Option<String>,
    /// Minimum Embedding similarity (0–1).
    #[arg(long, value_name = "NUMBER")]
    pub min_similarity: Option<String>,
    /// Minimum similarity for Entity comparison candidates (0–1).
    #[arg(long, value_name = "NUMBER")]
    pub entity_min_similarity: Option<String>,
    /// API key environment variable name. Defaults to the model's variable for generation and none for Embedding. Omit to keep the current setting only when the destination stays the same.
    #[arg(long, value_name = "NAME")]
    pub credential_env: Option<String>,
}

#[derive(Subcommand)]
pub(super) enum ConfigCommand {
    /// List public Worker settings.
    #[command(name = "ls")]
    List(Output),
    /// Read a public setting (schemaVersion, revision, waitHours, generationConcurrency,
    /// personaFullContextInterval, or queryVectorCache).
    ///
    /// Run memnive config get revision to read the current revision.
    Get {
        /// Configuration key to read.
        key: String,
        #[command(flatten)]
        output: Output,
    },
    /// Set a writable Worker setting.
    ///
    /// waitHours sets the quiet period before extraction or persona learning
    /// (nonnegative hours, default 1). Extraction waits from the last pending Memory save.
    /// generationConcurrency limits concurrent generation calls across extraction,
    /// entity judgments and persona learning
    /// (integer from 1 to 8, default 4).
    /// personaFullContextInterval repeats full persona context every N turns
    /// (0 or unset disables refresh, 1 sends full context every turn).
    /// queryVectorCache takes true or false (default true).
    /// Run memnive config set waitHours 2 --dry-run to review a change.
    Set {
        /// Configuration key to set.
        #[arg(value_enum)]
        key: ConfigKey,
        /// Value for the selected setting.
        value: String,
        #[command(flatten)]
        change: Change,
    },
    /// Reset public Worker configuration.
    Reset(Change),
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum ConfigKey {
    #[value(name = "personaFullContextInterval")]
    PersonaFullContextInterval,
    #[value(name = "waitHours")]
    WaitHours,
    #[value(name = "generationConcurrency")]
    GenerationConcurrency,
    #[value(name = "queryVectorCache")]
    QueryVectorCache,
}

#[derive(Args)]
#[command(verbatim_doc_comment)]
/// Run the MCP server over stdin/stdout (default) or Streamable HTTP.
///
/// Permissions come from launch arguments or MEMNIVE_* environment variables.
/// Arguments override environment values, including an explicitly empty list.
/// Omitted work grants give no work access. An active persona can still save
/// conversations and notes. Use --no-persona to disable it. Reconnect after changes.
///
/// For automatic Agent setup, run memnive install --agent codex.
/// Generic stdio and HTTP require an explicit persona. Supported hosts can inherit the home default.
pub(super) struct Serve {
    #[command(flatten)]
    pub selection: PersonaArgs,
    /// Serve /mcp on 127.0.0.1. All sessions on this listener share permissions.
    #[arg(long, requires = "port", conflicts_with_all = ["admin", "host", "session"])]
    pub http: bool,
    /// HTTP port. 0 chooses an available port.
    #[arg(long, requires = "http", value_name = "NUMBER", value_parser = unsigned::<u16>)]
    pub port: Option<u16>,
    /// Bearer token file in an existing private directory. Defaults to mcp.token in the data directory.
    #[arg(long, requires = "http", value_name = "PATH")]
    pub token_file: Option<PathBuf>,
    /// Expose only memory_read. Disable writes, capture, forgetting and persona access.
    #[arg(long, requires = "http", conflicts_with_all = ["persona", "write_scopes", "default_scope", "capture_scope"])]
    pub read_only: bool,
    /// Disable memory_forget preview and execution on this listener.
    #[arg(long, requires = "http")]
    pub no_forget: bool,
    /// Resolve access via Memnive's directory settings for the specified host.
    #[arg(long, value_enum)]
    pub host: Option<ServeHost>,
    /// Conversation namespace. Defaults to directory and grants no access.
    #[arg(long, value_name = "NAME")]
    pub connection: Option<String>,
    /// Use an external session ID for this connection.
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    #[command(flatten)]
    pub scopes: ScopeArgs,
    /// Expose only the administrative tool on this separate connection.
    #[arg(long, conflicts_with = "persona")]
    pub admin: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum ServeHost {
    ClaudeCode,
    Gemini,
    Agy,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum HookHost {
    ClaudeCode,
    Gemini,
    Agy,
}

#[derive(Args, Default, PartialEq)]
pub(super) struct ScopeArgs {
    /// Comma-separated readable Scopes (MEMNIVE_READ_SCOPES).
    #[arg(long, value_name = "NAMES")]
    pub read_scopes: Option<String>,
    /// Comma-separated writable Scopes, included in reads (MEMNIVE_WRITE_SCOPES).
    #[arg(long, value_name = "NAMES")]
    pub write_scopes: Option<String>,
    /// Default writable Scope (MEMNIVE_DEFAULT_SCOPE).
    #[arg(long, value_name = "NAME")]
    pub default_scope: Option<String>,
    /// Work log destination (MEMNIVE_CAPTURE_SCOPE). The connection can
    /// read and forget Memories in this Scope even while capture is off.
    #[arg(long, value_name = "NAME")]
    pub capture_scope: Option<String>,
}

#[derive(Subcommand)]
pub(super) enum Tool {
    /// Print the available tools and their JSON schemas
    List(ToolContext),
    /// Run a memory tool and print its JSON result
    Call {
        /// Tool name from memnive tool list.
        #[arg(value_parser = memnive::mcp::HOOKLESS_TOOLS)]
        tool_name: String,
        /// Tool arguments as JSON. Omit to read JSON from stdin.
        #[arg(long, value_name = "JSON")]
        json: Option<String>,
        #[command(flatten)]
        context: ToolContext,
    },
}

#[derive(Args)]
pub(super) struct ToolContext {
    /// Resolve directory permissions and persona here. Defaults to the current directory.
    #[arg(long, value_name = "PATH")]
    pub dir: Option<PathBuf>,
    #[command(flatten)]
    pub selection: PersonaArgs,
    #[command(flatten)]
    pub scopes: ScopeArgs,
    /// Source tag for capture and persona turns. Defaults to cli.
    #[arg(long, value_name = "NAME")]
    pub source: Option<String>,
}

#[derive(Args, Default)]
pub(super) struct PersonaArgs {
    /// Use this persona ID for the connection.
    #[arg(long, value_name = "ID", conflicts_with = "no_persona")]
    persona: Option<String>,
    /// Disable the persona for the connection.
    #[arg(long)]
    no_persona: bool,
}

impl PersonaArgs {
    pub fn resolve(
        &self,
        environment: Option<&std::ffi::OsStr>,
    ) -> Result<PersonaSelection, String> {
        let selection = if self.no_persona {
            PersonaSelection::Disabled
        } else {
            self.persona
                .clone()
                .map_or(PersonaSelection::Inherit, PersonaSelection::Explicit)
        };
        connection_selection(selection, environment)
    }

    pub fn selection(&self) -> Result<PersonaSelection, String> {
        self.resolve(std::env::var_os("MEMNIVE_PERSONA").as_deref())
    }
}

#[derive(Args)]
pub(super) struct Hook {
    #[command(flatten)]
    pub selection: PersonaArgs,
    #[arg(long, value_enum)]
    pub host: Option<HookHost>,
    // Codex identifies its registered Hook by the command string including --connection.
    #[arg(long)]
    pub connection: Option<String>,
}

#[derive(Args)]
/// Show Worker, runtime, storage, provider and background work status.
///
/// Check each registered Agent's Scopes, capture and persona in this directory.
/// Use memnive help init to change directory permissions and memnive help persona
/// use to change the persona. Review suggested commands before granting access.
pub(super) struct Status {
    #[arg(from_global)]
    pub home: Option<PathBuf>,
    /// Run read-only diagnostics, including the database path and size.
    #[arg(long, conflicts_with = "scope")]
    pub diagnose: bool,
    /// Scope name or ID to filter background status by.
    #[arg(long, value_name = "SCOPE")]
    pub scope: Option<String>,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args)]
/// Open the desktop Dashboard to manage memories and settings.
///
/// Close the desktop window or press Ctrl+C to finish.
/// Run memnive dashboard to open the desktop app.
pub(super) struct Dashboard {
    /// Run the HTTP preview and print its URL.
    #[arg(long)]
    pub http: bool,
    /// HTTP preview port. 0 chooses an available port.
    #[arg(long, requires = "http", value_name = "NUMBER", value_parser = unsigned::<u16>)]
    pub port: Option<u16>,
}

#[derive(Subcommand)]
pub(super) enum Connect {
    /// Print the MCP configuration for manual Agent setup without changing files.
    ///
    /// Use this when Memnive cannot configure the Agent automatically or when you
    /// prefer to copy the configuration yourself. Hooks and instructions are omitted.
    PrintConfig {
        /// Agent or MCP client configuration to print.
        #[arg(value_enum)]
        agent: PrintConfigAgent,
    },
    /// List registered integrations and their IDs.
    #[command(name = "ls")]
    List {
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        output: Output,
    },
    /// Check the configured MCP connection.
    Test {
        /// Agent to test.
        agent: Agent,
        #[command(flatten)]
        output: Output,
    },
    /// Add or remove one component (hook, instructions, skills, or Claude Code permissions).
    ///
    /// For example, run memnive connect update codex --add-component hook.
    Update(ConnectUpdate),
    /// Remove a registered integration.
    ///
    /// Run memnive connect remove codex --dry-run to preview removal.
    Remove {
        /// Agent to remove.
        agent: Agent,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum PrintConfigAgent {
    Codex,
    ClaudeCode,
    Gemini,
    Agy,
    Generic,
}

#[derive(Args)]
#[group(skip)]
#[command(group(clap::ArgGroup::new("component_action").required(true).args(["add_component", "remove_component"])))]
pub(super) struct ConnectUpdate {
    /// Agent to update.
    pub agent: Agent,
    /// Add this component.
    #[arg(long, value_enum)]
    pub add_component: Option<Component>,
    /// Remove this component.
    #[arg(long, value_enum)]
    pub remove_component: Option<Component>,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Component {
    Hook,
    Instructions,
    Permissions,
    Skills,
}

#[derive(Subcommand)]
pub(super) enum Worker {
    /// Clear the in-memory query Vector cache. Stored records and Vectors are preserved.
    #[command(after_long_help = "Fields for --input JSON: none")]
    ClearCache(admin::Input),
    /// Show the local Worker state without starting it.
    Status(Output),
    /// Start the Worker and keep it running.
    Start(Confirm),
    /// Stop the running Worker.
    Stop(WorkerStop),
    /// Stop the Worker and start a persistent Worker with this command's environment.
    Restart(WorkerRestart),
    /// Read Worker logs.
    Logs(WorkerLogs),
}

#[derive(Args)]
pub(super) struct WorkerStop {
    /// Force the Worker to stop.
    #[arg(long)]
    pub force: bool,
    #[command(flatten)]
    pub restart: WorkerRestart,
}

#[derive(Args, Clone, Copy)]
pub(super) struct WorkerRestart {
    /// Stop timeout, from 1s to 10m (default 30s).
    #[arg(long, value_name = "DURATION", value_parser = duration)]
    pub timeout: Option<Duration>,
    #[command(flatten)]
    pub confirm: Confirm,
}

fn duration(value: &str) -> Result<Duration, &'static str> {
    let (amount, multiplier) = if let Some(amount) = value.strip_suffix("ms") {
        (amount, 1)
    } else if let Some(amount) = value.strip_suffix('s') {
        (amount, 1_000)
    } else if let Some(amount) = value.strip_suffix('m') {
        (amount, 60_000)
    } else {
        (value, 1)
    };
    unsigned::<u64>(amount)
        .map_err(|_| "--timeout must be a duration such as 30s")?
        .checked_mul(multiplier)
        .filter(|n| (1_000..=600_000).contains(n))
        .map(Duration::from_millis)
        .ok_or("--timeout must be between 1s and 10m")
}

fn unsigned<T: std::str::FromStr>(value: &str) -> Result<T, &'static str> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Expected an unsigned decimal integer.");
    }
    value.parse().map_err(|_| "Integer out of range.")
}

#[derive(Args)]
pub(super) struct WorkerLogs {
    /// Show entries at or after this timestamp.
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,
    /// Filter by log level.
    #[arg(long)]
    pub level: Option<String>,
    /// Continue reading new log entries.
    #[arg(long)]
    pub follow: bool,
    #[command(flatten)]
    pub page: Page,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args, Clone, Copy)]
pub(super) struct WorkerProcess {
    #[arg(long, value_name = "MS", value_parser = idle_timeout)]
    pub idle_timeout_ms: Option<u64>,
}

fn idle_timeout(value: &str) -> Result<u64, &'static str> {
    let milliseconds = unsigned(value)?;
    if milliseconds > 30 * 60 * 1_000 {
        return Err("Idle timeout exceeds 30 minutes.");
    }
    Ok(milliseconds)
}

#[derive(Args)]
pub(super) struct RuntimeRelease {
    /// Directory whose SHA256SUMS and manifest hashes check asset integrity; trust its source.
    #[arg(long, value_name = "DIR")]
    pub release: PathBuf,
    /// GitHub repository that publishes this release. Required on first install.
    #[arg(long, value_name = "OWNER/NAME")]
    pub repository: Option<String>,
    #[arg(long, hide = true)]
    pub local_checkout: Option<PathBuf>,
    #[command(flatten)]
    pub change: Change,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

pub(super) fn completion(
    shell: CompletionShell,
    output: &mut dyn std::io::Write,
) -> std::io::Result<()> {
    use clap_complete::Generator;
    let shell = match shell {
        CompletionShell::Bash => clap_complete::Shell::Bash,
        CompletionShell::Zsh => clap_complete::Shell::Zsh,
        CompletionShell::Fish => clap_complete::Shell::Fish,
    };
    // The static generators include hidden subcommands if passed the full tree.
    let definition = Cli::command();
    let mut command = clap::Command::new("memnive")
        .version(env!("CARGO_PKG_VERSION"))
        .disable_help_subcommand(true)
        .disable_version_flag(true)
        .args(definition.get_arguments().cloned())
        .subcommands(
            definition
                .get_subcommands()
                .filter(|command| !command.is_hide_set())
                .cloned(),
        );
    command.set_bin_name("memnive");
    command.build();
    shell.try_generate(&command, output)?;
    output.flush()
}

pub(super) fn help(commands: &[String]) -> Result<(), clap::Error> {
    print!("{}", help_text(commands)?);
    Ok(())
}

pub(super) fn help_text(commands: &[String]) -> Result<String, clap::Error> {
    let mut root = Cli::command();
    root.build();
    let mut command = &mut root;
    for name in commands {
        if !command.find_subcommand(name).is_some_and(|topic| {
            !topic.is_hide_set() || matches!(name.as_str(), "serve" | "completion")
        }) {
            return Err(command.error(
                ErrorKind::InvalidSubcommand,
                format!("Unknown help topic: {name}"),
            ));
        }
        command = command
            .find_subcommand_mut(name)
            .expect("resolved help topic");
    }
    Ok(command.render_long_help().to_string())
}

/// Default home is resolved when a command needs local state.
pub(super) fn default_home() -> std::io::Result<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| std::io::Error::other("Home directory unavailable"))
        .and_then(home_path)
}

/// Return the command prefix recognized by clap even when parsing failed.
pub(super) fn recognized_command(args: &[OsString]) -> String {
    let Ok(matches) = Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(args)
    else {
        return "memnive".into();
    };
    let mut names = Vec::new();
    let mut matches = &matches;
    while let Some((name, child)) = matches.subcommand() {
        names.push(name);
        matches = child;
    }
    if names.is_empty() {
        "memnive".into()
    } else {
        names.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_warns_about_replacement_and_keeps_internal_commands_hidden() {
        let text = help_text(&["init".into()]).unwrap();
        assert!(text.contains("Either --read-scopes or --write-scopes replaces"));
        for command in ["__hook", "__worker", "__remote", "unknown"] {
            assert_eq!(
                help_text(&[command.into()]).unwrap_err().kind(),
                ErrorKind::InvalidSubcommand
            );
        }
    }

    #[test]
    fn status_commands_parse_as_cli_invocations() {
        use memnive::status_command::{Issue, Kind, ReadScope, command};

        let parse = |issue| {
            let example = command(issue)
                .expect("server command")
                .replace("<provider-id>", "-demo");
            Cli::try_parse_from(shlex::split(&example).unwrap())
                .unwrap_or_else(|error| panic!("{example}: {error}"))
                .command
        };
        for kind in [
            Kind::Llm("plan"),
            Kind::Llm("contents"),
            Kind::Llm("entity"),
            Kind::Vector("memory"),
        ] {
            let id = "01900000-0000-4000-8000-000000000001";
            for (name, expected) in [
                ("work", "work"),
                ("--example", "--example"),
                ("Chris's $(work)", "Chris's $(work)"),
                ("01900000-0000-4000-8000-000000000002", id),
            ] {
                let scope = ReadScope { name, id };
                let Command::Admin(Admin::Scope(Scope::Update {
                    scope: target,
                    confirm,
                    ..
                })) = parse(Issue::Permission { scope, kind })
                else {
                    panic!("expected scope update");
                };
                assert_eq!(target.as_deref(), Some(expected));
                assert!(!confirm.yes);

                let Command::Admin(Admin::Work(Work::Retry {
                    scope: target,
                    confirm,
                    ..
                })) = parse(Issue::SavedFailure { scope, kind })
                else {
                    panic!("expected work retry");
                };
                assert_eq!(
                    target.as_deref(),
                    matches!(kind, Kind::Llm(_)).then_some(expected)
                );
                assert!(!confirm.yes);
            }
            parse(Issue::Reason(
                "PROVIDER_UNAVAILABLE",
                Some(kind.capability()),
            ));
        }
        for code in [
            "PROVIDER_UNAVAILABLE",
            "EMBEDDING_REQUIRED",
            "CREDENTIAL_MISSING",
            "AUTHENTICATION_FAILED",
            "MODEL_UNAVAILABLE",
        ] {
            parse(Issue::Reason(code, None));
        }
    }

    #[test]
    fn update_local_accepts_an_optional_directory_and_excludes_other_actions() {
        let parse = |args: &[&str]| Cli::try_parse_from(["memnive", "update"].iter().chain(args));
        for (args, dir) in [
            (&["--local"][..], None),
            (&["--local", "/path/to/repo"], Some("/path/to/repo")),
            (&["--local=/path/to/repo"], Some("/path/to/repo")),
            (&["--local", "--yes"], None),
            (&["--local", "--dry-run"], None),
            (&["--local", "./0.2.0", "--json"], Some("./0.2.0")),
        ] {
            let Command::Update(update) = parse(args).unwrap().command else {
                unreachable!()
            };
            assert_eq!(update.local, Some(dir.map(PathBuf::from)));
            assert_eq!(update.change.confirm.yes, args.contains(&"--yes"));
            assert_eq!(update.change.dry_run, args.contains(&"--dry-run"));
            assert_eq!(update.change.confirm.json, args.contains(&"--json"));
        }
        for action in ["--check", "--rollback", "--recover", "v0.2.0", "0.2.0"] {
            assert!(parse(&["--local", action]).is_err());
            assert!(parse(&[action, "--local"]).is_err());
            assert!(parse(&["--local", ".", action]).is_err());
        }
    }

    #[test]
    fn remote_modes_and_secret_input() {
        let parse = |args: &[&str]| Cli::try_parse_from(["memnive", "remote"].iter().chain(args));
        for args in [
            &["serve", "--port", "47321"][..],
            &["serve", "--off"],
            &["code"],
            &["devices"],
            &["revoke", "id"],
            &[
                "join",
                "--host",
                "example",
                "--port",
                "47321",
                "--code-stdin",
            ],
            &["leave"],
            &["leave", "--discard-pending"],
            &[
                "join",
                "--host",
                "example",
                "--port",
                "47321",
                "--no-upload",
                "--yes",
            ],
            &["online", "--no-upload", "--yes"],
            &[
                "online", "--upload", "--map", "a=b", "--map", "c=new", "--yes",
            ],
            &["offline", "--download", "--yes"],
            &["offline", "--no-download", "--keep-pending", "--yes"],
        ] {
            assert!(parse(args).is_ok(), "{args:?}");
        }
        for args in [
            &["serve"][..],
            &[
                "join",
                "--host",
                "example",
                "--port",
                "47321",
                "--discard-pending",
            ],
            &["online", "--upload", "--no-upload"],
            &["online", "--no-upload", "--map", "a=b"],
            &["offline", "--download", "--no-download"],
            &["offline", "--download", "--keep-pending"],
            &["serve", "--port", "0"],
            &["serve", "--off", "--port", "47321"],
            &[
                "join", "--host", "example", "--port", "47321", "--code", "secret",
            ],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn hook_accepts_registered_flags() {
        let args = ["memnive", "__hook", "--host", "agy", "--connection", "id"];
        assert!(Cli::try_parse_from(args).is_ok());
    }

    #[test]
    fn persona_inspection_replay_flags() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["memnive", "persona", "inspect", "sky"].iter().chain(args))
        };
        assert!(
            parse(&[
                "--hook",
                "--directory",
                ".",
                "--prior-query",
                "a",
                "--prior-query",
                "b",
                "--query",
                "c"
            ])
            .is_ok()
        );
        assert!(parse(&["--follow-up"]).is_ok());
        assert!(parse(&["--follow-up", "--prior-query", "a"]).is_err());
    }

    #[test]
    fn persona_recovery_modes_and_filters_are_exclusive() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["memnive", "persona", "recover"].iter().chain(args))
        };
        for mode in ["--discard-undeliverable", "--discard-incomplete"] {
            assert!(parse(&[mode, "--persona", "mira"]).is_ok());
            assert!(parse(&[mode, "--discard-remote-save"]).is_err());
        }
        assert!(parse(&["--discard-incomplete", "--discard-undeliverable"]).is_err());
        assert!(parse(&["--discard-remote-save", "--persona", "mira"]).is_err());
        assert!(parse(&["--persona", "mira"]).is_err());
    }

    #[test]
    fn clap_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn usage_keeps_the_command_name_with_a_windows_executable() {
        for (arg, expected) in [
            ("tool", "Usage: memnive tool [OPTIONS] <COMMAND>"),
            ("config", "Usage: memnive config [OPTIONS] <COMMAND>"),
            ("--help", "Usage: memnive [OPTIONS] <COMMAND>"),
        ] {
            let output = Cli::try_parse_from(["memnive.exe", arg])
                .err()
                .expect("usage or help")
                .to_string();
            assert!(output.contains(expected), "{output}");
        }
    }

    #[test]
    fn scope_create_log_of_excludes_name_aliases_and_paths() {
        let create = ["memnive", "admin", "scope", "create"];
        assert!(Cli::try_parse_from(create).is_err());
        let log = create.into_iter().chain(["--log-of", "project"]);
        assert!(Cli::try_parse_from(log.clone()).is_ok());
        for flag in ["--name", "--aliases", "--paths"] {
            let error = Cli::try_parse_from(log.clone().chain([flag, "[]"]))
                .err()
                .expect("conflicting log Scope arguments");
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{flag}");
        }
    }

    #[test]
    fn admin_input_conflicts_with_explicit_worker_fields() {
        for arguments in [
            &["admin", "scope", "update", "--allow-generation", "false"][..],
            &["admin", "scope", "show", "S1"],
            &["admin", "scope", "create", "--log-of", "project"],
            &["provider", "ls", "--limit", "1"],
            &["provider", "test", "fixture"],
            &["history", "import", "--codex-root", "sessions"],
            &["history", "import", "--mappings", "{}"],
        ] {
            let args = ["memnive"]
                .into_iter()
                .chain(arguments.iter().copied())
                .chain(["--input", "{}"]);
            let error = Cli::try_parse_from(args)
                .err()
                .expect("conflicting Worker fields");
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{arguments:?}");
        }
    }

    #[test]
    fn admin_input_accepts_cli_controls_and_implicit_field_defaults() {
        for arguments in [
            &["backup", "create", "--yes", "--json"][..],
            &["backup", "restore", "--confirm", "id"],
            &["data", "purge", "--dry-run"],
        ] {
            let args = ["memnive", "admin"]
                .into_iter()
                .chain(arguments.iter().copied())
                .chain(["--input", "{}"]);
            assert!(Cli::try_parse_from(args).is_ok(), "{arguments:?}");
        }
    }

    #[test]
    fn tool_help_covers_names_and_shared_context() {
        let mut command = Cli::command();
        let tool = command.find_subcommand_mut("tool").unwrap();
        for name in ["list", "call"] {
            let help = tool
                .find_subcommand_mut(name)
                .unwrap()
                .render_long_help()
                .to_string();
            for flag in [
                "--dir",
                "--persona",
                "--no-persona",
                "--read-scopes",
                "--write-scopes",
                "--default-scope",
                "--capture-scope",
                "--source",
            ] {
                assert!(help.contains(flag), "{help}");
            }
            if name == "call" {
                for tool in memnive::mcp::HOOKLESS_TOOLS {
                    assert!(help.contains(tool), "{help}");
                }
                assert!(help.contains("--json") && help.contains("stdin"));
            }
        }
    }

    #[test]
    fn home_is_global_and_validated_at_each_level() {
        let home = std::env::current_dir().unwrap();
        for (prefix, suffix) in [
            (&[][..], &["config", "get", "revision"][..]),
            (&["config"][..], &["get", "revision"][..]),
            (&["config", "get", "revision"][..], &[][..]),
            (&["admin", "scope"][..], &["ls"][..]),
            (&["help", "tool", "call"][..], &[][..]),
        ] {
            let args = ["memnive"]
                .into_iter()
                .chain(prefix.iter().copied())
                .chain(["--home", home.to_str().unwrap()])
                .chain(suffix.iter().copied());
            assert_eq!(
                Cli::try_parse_from(args).unwrap().home.as_deref(),
                Some(home.as_path())
            );
        }
        for path in ["relative", ""] {
            assert!(Cli::try_parse_from(["memnive", "--home", path, "status"]).is_err());
        }
        let traversal = home.join("..");
        assert!(
            Cli::try_parse_from(["memnive", "status", "--home", traversal.to_str().unwrap()])
                .is_err()
        );
    }

    #[test]
    fn dashboard_requires_http_for_an_explicit_port() {
        let options = |args: &[&str]| {
            Cli::try_parse_from(["memnive", "dashboard"].iter().chain(args)).map(|cli| {
                let Command::Dashboard(options) = cli.command else {
                    unreachable!()
                };
                (options.http, options.port)
            })
        };
        assert_eq!(options(&[]).unwrap(), (false, None));
        assert_eq!(options(&["--http"]).unwrap(), (true, None));
        assert!(options(&["--port", "0"]).is_err());
        for value in ["0", "65535"] {
            assert_eq!(
                options(&["--http", "--port", value]).unwrap(),
                (true, Some(value.parse().unwrap()))
            );
        }
        for value in ["", "-1", "+1", "1.5", "65536", "NaN"] {
            assert!(options(&["--http", "--port", value]).is_err());
        }
    }

    #[test]
    fn internal_worker_idle_timeout_is_optional_and_bounded() {
        let options = |args: &[&str]| {
            Cli::try_parse_from(["memnive", "__worker"].iter().chain(args)).map(|cli| {
                let Command::RunWorker(options) = cli.command else {
                    unreachable!()
                };
                options.idle_timeout_ms
            })
        };
        assert_eq!(options(&[]).unwrap(), None);
        for value in ["0", "1800000"] {
            assert_eq!(
                options(&["--idle-timeout-ms", value]).unwrap(),
                Some(value.parse().unwrap())
            );
        }
        assert!(options(&["--idle-timeout-ms", "1800001"]).is_err());
    }
}
