use super::cli_args::{PrintConfigAgent, ScopeArgs, Serve, ServeHost};
use memnive::{
    hook::Host,
    host_setup::mcp_config,
    mcp::{ConnectionOptions, ConversationSource},
};
use memnive_protocol::access::{MemoryAccess, PersonaSelection};
use serde_json::json;
use std::{
    collections::HashMap,
    ffi::OsString,
    io::{self, Read},
    path::{Path, PathBuf},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, ReadBuf},
    sync::mpsc,
};

const READ_SCOPES: &str = "MEMNIVE_READ_SCOPES";
const WRITE_SCOPES: &str = "MEMNIVE_WRITE_SCOPES";
const DEFAULT_SCOPE: &str = "MEMNIVE_DEFAULT_SCOPE";
const CAPTURE_SCOPE: &str = "MEMNIVE_CAPTURE_SCOPE";

pub(super) fn print_config(agent: PrintConfigAgent) -> Result<(), serde_json::Error> {
    let placement = match agent {
        PrintConfigAgent::Codex => {
            "Add the table to ~/.codex/config.toml (or $CODEX_HOME/config.toml)."
        }
        PrintConfigAgent::ClaudeCode => {
            "Merge the entry into mcpServers in ~/.claude.json (or $CLAUDE_CONFIG_DIR/.claude.json)."
        }
        PrintConfigAgent::Gemini => {
            "Merge the entry into mcpServers in ~/.gemini/settings.json (or $GEMINI_CLI_HOME/.gemini/settings.json)."
        }
        PrintConfigAgent::Agy => {
            "Merge the entry into mcpServers in ~/.gemini/config/mcp_config.json."
        }
        PrintConfigAgent::Generic => {
            "Merge the entry into mcpServers in your MCP client's configuration file. Use your own Scope names."
        }
    };
    eprintln!(
        "# {placement}\n\
         # Omitted work permissions deny access to work Scopes. Persona access is separate.\n\
         # For registered integrations, use memnive init to set work permissions per directory.\n\
         # This configuration includes MCP only. Hooks and memory instructions are omitted."
    );
    let snippet = match agent {
        PrintConfigAgent::Codex => mcp_config::codex(),
        PrintConfigAgent::ClaudeCode => {
            eprintln!(
                "# Or register the same server with this command.\n{}",
                mcp_config::claude_add_command()
            );
            serde_json::to_string_pretty(&mcp_config::servers(&mcp_config::claude_entry()))?
        }
        PrintConfigAgent::Gemini => {
            serde_json::to_string_pretty(&mcp_config::servers(&mcp_config::gemini_entry()))?
        }
        PrintConfigAgent::Agy => {
            serde_json::to_string_pretty(&mcp_config::servers(&mcp_config::agy_entry()))?
        }
        PrintConfigAgent::Generic => {
            let entry = mcp_config::generic_entry(&json!({
                READ_SCOPES: "global,project,project-log",
                WRITE_SCOPES: "project",
                DEFAULT_SCOPE: "project",
                CAPTURE_SCOPE: "project-log",
            }));
            serde_json::to_string_pretty(&mcp_config::servers(&entry))?
        }
    };
    println!("{snippet}");
    Ok(())
}

/// Keep OS strings until the host and CLI overrides are known.
pub fn environment() -> HashMap<String, OsString> {
    [
        "CLAUDE_PROJECT_DIR",
        "MEMNIVE_PERSONA",
        mcp_config::MCP_HOST,
        READ_SCOPES,
        WRITE_SCOPES,
        DEFAULT_SCOPE,
        CAPTURE_SCOPE,
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.to_owned(), value)))
    .collect()
}

fn variable(environment: &HashMap<String, OsString>, key: &str) -> Result<Option<String>, String> {
    environment
        .get(key)
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} must be UTF-8"))
        })
        .transpose()
}

fn check_for_updates(home: &Path) {
    let home = home.to_owned();
    // Runtime shutdown drops the task and kills any gh process it still owns.
    tokio::spawn(async move { memnive::release::update_check::refresh(&home).await });
}

fn stdio_host(args: &Serve, environment: &HashMap<String, OsString>) -> Option<Host> {
    if args.http || args.admin {
        return None;
    }
    match args.host {
        Some(ServeHost::ClaudeCode) if environment.contains_key("CLAUDE_PROJECT_DIR") => {
            Some(Host::ClaudeCode)
        }
        Some(ServeHost::Gemini) => Some(Host::Gemini),
        Some(ServeHost::Agy) => Some(Host::Agy),
        // Codex replaces args per project but merges the global MCP environment.
        None if environment
            .get(mcp_config::MCP_HOST)
            .is_some_and(|v| v == Host::Codex.source()) =>
        {
            Some(Host::Codex)
        }
        _ => None,
    }
}

pub(super) async fn run(home: &Path, args: Serve) -> Result<(), Box<dyn std::error::Error>> {
    let port = args.port;
    #[cfg(feature = "mcp-http")]
    let (token_file, policy) = {
        use memnive::mcp::HttpPolicy;
        let policy = if args.read_only {
            HttpPolicy::ReadOnly
        } else if args.no_forget {
            HttpPolicy::NoForget
        } else {
            HttpPolicy::Standard
        };
        (args.token_file.clone(), policy)
    };
    let environment = environment();
    let host = stdio_host(&args, &environment);
    let options = options(home, args, &environment, std::env::current_dir()?)?;
    let signal = super::shutdown_signal()?;
    tokio::pin!(signal);
    if let Some(port) = port {
        #[cfg(not(feature = "mcp-http"))]
        {
            let _ = port;
            return Err("serve --http requires a build with the mcp-http feature".into());
        }
        #[cfg(feature = "mcp-http")]
        {
            super::cli_worker::require_initialized(home)?;
            // Validate the explicit target before publishing a listener or token.
            if let PersonaSelection::Explicit(id) = &options.persona {
                super::cli_worker::connect(home, options.clone(), None)
                    .await
                    .map_err(|error| format!("Cannot start HTTP with persona {id}: {error}"))?;
            }
            let server = memnive::mcp::HttpServer::bind_with_options(
                home,
                port,
                token_file.as_deref(),
                policy,
            )
            .await?;
            eprintln!("MCP listening on http://{}/mcp", server.address()?);
            eprintln!("Bearer token file: {}", server.token_path().display());
            if token_file.is_none() && policy != memnive::mcp::HttpPolicy::Standard {
                eprintln!(
                    "Warning: The default mcp.token is shared across listeners. This listener's restrictions do not isolate permissions if another listener uses the same token. Use a separate --token-file."
                );
            } else if token_file.is_none() {
                eprintln!(
                    "HTTP listeners using the default token in this Memnive home share mcp.token."
                );
            }
            check_for_updates(home);
            let home = home.to_owned();
            let connect = move || {
                let home = home.clone();
                let options = options.clone();
                async move {
                    super::cli_worker::connect(&home, options, None)
                        .await
                        .inspect_err(|error| eprintln!("MCP session could not start: {error}"))
                }
            };
            tokio::select! {
                _ = &mut signal => {},
                () = server.serve(connect) => {},
            }
            return Ok(());
        }
    }
    check_for_updates(home);
    let server = tokio::select! {
        biased;
        _ = &mut signal => return Ok(()),
        server = super::cli_worker::connect(home, options, host) => server?,
    };
    memnive::mcp::serve(server, stdin(), tokio::io::stdout(), &mut signal)
        .await
        .map_err(|error| format!("memnive stdio error: {error}"))?;
    Ok(())
}

fn options(
    home: &Path,
    args: Serve,
    environment: &HashMap<String, OsString>,
    directory: PathBuf,
) -> Result<ConnectionOptions, String> {
    let persona = if args.read_only {
        PersonaSelection::Disabled
    } else if args.admin {
        // Clap rejects an explicit --persona on this connection.
        args.selection.resolve(None)?
    } else {
        args.selection
            .resolve(environment.get("MEMNIVE_PERSONA").map(OsString::as_os_str))?
    };
    if let Some(host) = args.host {
        let name = match host {
            ServeHost::ClaudeCode => "claude-code",
            ServeHost::Gemini => "gemini",
            ServeHost::Agy => "agy",
        };
        if args.admin || args.scopes != ScopeArgs::default() {
            return Err(format!(
                "--host {name} cannot be combined with access flags or --admin."
            ));
        }
        if args
            .connection
            .as_deref()
            .is_some_and(|name| name != "directory")
        {
            return Err(format!("--host {name} requires the directory connection."));
        }
        let (directory, has_project) = match host {
            ServeHost::ClaudeCode => match variable(environment, "CLAUDE_PROJECT_DIR")? {
                Some(project) => (
                    memnive::claude_code_hook::project_directory(Path::new(&project))
                        .map_err(|error| error.to_string())?,
                    true,
                ),
                None => (directory, false),
            },
            ServeHost::Gemini | ServeHost::Agy => (directory, true),
        };
        let access = has_project
            .then(|| {
                memnive::directory_settings::resolve_memnive(home, &directory)
                    .ok()
                    .flatten()
            })
            .flatten()
            .map_or_default(|resolved| resolved.settings.access);
        return Ok(ConnectionOptions {
            conversations: matches!(host, ServeHost::Agy).then_some(ConversationSource {
                capture_source: memnive::hook::Host::Agy.source(),
                meta_key: "antigravity.google/conversation_id",
            }),
            persona,
            has_hooks: true,
            project_path: directory,
            connection: "directory".into(),
            session: args.session,
            access,
            admin: false,
        });
    }
    let mut scopes = args.scopes;
    if args.read_only {
        // Explicit empty overrides suppress inherited grants before validation.
        scopes.write_scopes = Some(String::new());
        scopes.default_scope = Some(String::new());
        scopes.capture_scope = Some(String::new());
    }
    let access = explicit_access(scopes, environment)?.unwrap_or_default();
    Ok(ConnectionOptions {
        conversations: None,
        persona,
        has_hooks: !args.http,
        project_path: directory,
        connection: args.connection.unwrap_or_else(|| "directory".into()),
        session: args.session,
        access,
        admin: args.admin,
    })
}

/// Any supplied scope setting selects a complete explicit grant. Empty values
/// clear permissions and must not fall back to directory settings.
pub(super) fn explicit_access(
    args: ScopeArgs,
    environment: &HashMap<String, OsString>,
) -> Result<Option<MemoryAccess>, String> {
    if args == ScopeArgs::default()
        && ![READ_SCOPES, WRITE_SCOPES, DEFAULT_SCOPE, CAPTURE_SCOPE]
            .iter()
            .any(|key| environment.contains_key(*key))
    {
        return Ok(None);
    }
    let get = |value: Option<String>, key| match value {
        Some(_) => Ok(value),
        None => variable(environment, key),
    };
    let list = |value, key| -> Result<Vec<String>, String> {
        Ok(get(value, key)?
            .filter(|s| !s.is_empty())
            .map_or_default(|s| {
                s.split(',')
                    .map(|name| name.trim_matches(js_whitespace).to_owned())
                    .collect()
            }))
    };
    let writes = list(args.write_scopes, WRITE_SCOPES)?;
    let default = get(args.default_scope, DEFAULT_SCOPE)?
        .or_else(|| (writes.len() == 1).then(|| writes[0].clone()))
        .filter(|s| !s.is_empty());
    let access = MemoryAccess {
        read_scopes: list(args.read_scopes, READ_SCOPES)?,
        write_scopes: writes,
        write_scope: default,
        capture_scope: get(args.capture_scope, CAPTURE_SCOPE)?.filter(|s| !s.is_empty()),
    };
    access.validate()?;
    Ok(Some(access))
}

fn js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub(super) async fn read_input_bytes() -> io::Result<Vec<u8>> {
    let limit = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES as u64;
    let mut bytes = Vec::new();
    stdin().take(limit + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Input exceeds 8 MiB.",
        ));
    }
    Ok(bytes)
}

// Tokio stdin uses a blocking-pool read that prevents runtime shutdown until
// the host closes its pipe. A bounded reader on a detached OS thread lets the
// CLI finish after SIGTERM even when the host leaves stdin open.
pub fn stdin() -> impl AsyncRead + Unpin {
    let (sender, receiver) = mpsc::channel(2);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut bytes = vec![0; 8192];
            let result = input.read(&mut bytes).map(|count| {
                bytes.truncate(count);
                bytes
            });
            let done = result.as_ref().map_or(true, Vec::is_empty);
            if sender.blocking_send(result).is_err() || done {
                break;
            }
        }
    });
    Stdin {
        receiver,
        pending: io::Cursor::new(Vec::new()),
    }
}
struct Stdin {
    receiver: mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: io::Cursor<Vec<u8>>,
}
impl AsyncRead for Stdin {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buffer.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if self.pending.position() as usize == self.pending.get_ref().len() {
            match std::task::ready!(self.receiver.poll_recv(cx)) {
                Some(Ok(bytes)) => self.pending = io::Cursor::new(bytes),
                Some(Err(error)) => return Poll::Ready(Err(error)),
                None => return Poll::Ready(Ok(())),
            }
        }
        let start = self.pending.position() as usize;
        let count = buffer.remaining().min(self.pending.get_ref().len() - start);
        buffer.put_slice(&self.pending.get_ref()[start..start + count]);
        self.pending.set_position((start + count) as u64);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_args::{Cli, Command};
    use clap::Parser;

    fn parse_options(
        args: &[OsString],
        environment: &HashMap<String, OsString>,
        directory: PathBuf,
    ) -> Result<ConnectionOptions, String> {
        let cli = Cli::try_parse_from(
            [OsString::from("memnive"), "serve".into()]
                .iter()
                .chain(args),
        )
        .map_err(|error| error.to_string())?;
        let Command::Serve(serve) = cli.command else {
            unreachable!("serve test arguments")
        };
        super::options(&cli.home.unwrap(), serve, environment, directory)
    }
    #[test]
    fn persona_cli_precedence_and_connection_boundaries() {
        let home = tempfile::tempdir().unwrap();
        let parse = |args: &[&str], env: Option<&str>| {
            let mut argv = vec!["--home".into(), home.path().into()];
            argv.extend(args.iter().map(OsString::from));
            let mut variables = HashMap::new();
            if let Some(value) = env {
                variables.insert("MEMNIVE_PERSONA".into(), value.into());
            }
            parse_options(&argv, &variables, home.path().to_owned()).map(|o| o.persona)
        };
        assert_eq!(parse(&[], None).unwrap(), PersonaSelection::Inherit);
        assert_eq!(
            parse(&[], Some("mira")).unwrap(),
            PersonaSelection::Explicit("mira".into())
        );
        assert_eq!(
            parse(&["--persona", "yuki"], Some("bad id")).unwrap(),
            PersonaSelection::Explicit("yuki".into())
        );
        assert_eq!(
            parse(&["--no-persona"], Some("mira")).unwrap(),
            PersonaSelection::Disabled
        );
        assert_eq!(parse(&[], Some("")).unwrap(), PersonaSelection::Disabled);
        for value in ["mira", "bad id", ""] {
            assert_eq!(
                parse(&["--admin"], Some(value)).unwrap(),
                PersonaSelection::Inherit
            );
        }
        assert!(parse(&["--admin", "--persona", "mira"], None).is_err());
        assert!(parse(&["--persona", "mira", "--no-persona"], None).is_err());
        assert!(parse(&["--persona", "../mira"], None).is_err());
        assert_eq!(
            parse(&["--http", "--port", "0"], Some("mira")).unwrap(),
            PersonaSelection::Explicit("mira".into())
        );
        assert_eq!(
            parse(&["--http", "--port", "0", "--no-persona"], Some("mira")).unwrap(),
            PersonaSelection::Disabled
        );
    }

    #[test]
    fn persona_host_is_independent_of_codex_project_grants() {
        let host = |args: &[&str], marker: Option<&str>| {
            let cli =
                Cli::try_parse_from(["memnive", "serve"].into_iter().chain(args.iter().copied()))
                    .unwrap();
            let Command::Serve(serve) = cli.command else {
                unreachable!()
            };
            let mut environment = HashMap::new();
            if let Some(value) = marker {
                environment.insert("MEMNIVE_MCP_HOST".into(), value.into());
            }
            stdio_host(&serve, &environment)
        };
        assert_eq!(host(&[], None), None);
        assert_eq!(host(&[], Some("agy")), None);
        assert_eq!(host(&[], Some("codex")), Some(Host::Codex));
        assert_eq!(
            host(&["--read-scopes", "work"], Some("codex")),
            Some(Host::Codex)
        );
        assert_eq!(
            host(&["--host", "gemini"], Some("codex")),
            Some(Host::Gemini)
        );
        assert_eq!(host(&["--host", "agy"], None), Some(Host::Agy));
        for flags in [
            &["--admin"][..],
            &["--http", "--port", "0"],
            &["--host", "claude-code"],
        ] {
            assert_eq!(host(flags, Some("codex")), None);
        }
    }

    #[test]
    fn http_requires_a_port_and_validates_capture_grants() {
        let home = tempfile::tempdir().unwrap();
        let parse = |flags: &[&str], environment: &HashMap<String, OsString>| {
            let mut args = vec![OsString::from("--home"), home.path().into()];
            args.extend(flags.iter().map(OsString::from));
            parse_options(&args, environment, home.path().into())
        };
        for flags in [
            &["--http"][..],
            &["--port=1234"],
            &["--http", "--port=1234", "--admin"],
            &["--http", "--port=1234", "--session=user"],
            &["--http", "--port=1234", "--host=agy"],
        ] {
            assert!(parse(flags, &HashMap::new()).is_err(), "{flags:?}");
        }
        let flags = ["--http", "--port=1234", "--write-scopes=work"];
        let mut env = HashMap::from([
            (CAPTURE_SCOPE.into(), "work".into()),
            (READ_SCOPES.into(), "work".into()),
        ]);
        assert!(parse(&flags, &env).is_err()); // writable
        env.insert(CAPTURE_SCOPE.into(), "log".into());
        assert!(parse(&flags, &env).is_err()); // unreadable
        env.insert(READ_SCOPES.into(), "work,log".into());
        assert_eq!(
            parse(&flags, &env).unwrap().access.capture_scope.as_deref(),
            Some("log")
        );
        env.remove(CAPTURE_SCOPE);
        let flags = [
            "--http",
            "--port=1234",
            "--write-scopes=work",
            "--capture-scope=log",
        ];
        let options = parse(&flags, &env).unwrap();
        assert!(!options.has_hooks);
        assert_eq!(options.access.capture_scope.as_deref(), Some("log"));
        assert_eq!(options.access.write_scope.as_deref(), Some("work"));
    }

    #[test]
    fn listener_flags_require_http_and_read_only_overrides_inherited_permissions() {
        let home = tempfile::tempdir().unwrap();
        let env = HashMap::from([
            (READ_SCOPES.into(), "work,log".into()),
            (WRITE_SCOPES.into(), "work".into()),
            (DEFAULT_SCOPE.into(), "work".into()),
            (CAPTURE_SCOPE.into(), "log".into()),
            ("MEMNIVE_PERSONA".into(), "mira".into()),
        ]);
        let parse = |flags: &[&str]| {
            let mut args = vec![OsString::from("--home"), home.path().into()];
            args.extend(flags.iter().map(OsString::from));
            parse_options(&args, &env, home.path().into())
        };
        for flag in ["--read-only", "--no-forget", "--token-file=listener.token"] {
            assert!(parse(&[flag]).is_err(), "{flag}");
        }
        for flag in [
            "--persona=mira",
            "--write-scopes=work",
            "--default-scope=work",
            "--capture-scope=log",
        ] {
            assert!(
                parse(&["--http", "--port=0", "--read-only", flag]).is_err(),
                "{flag}"
            );
        }
        let read = parse(&[
            "--http",
            "--port=0",
            "--read-only",
            "--token-file=listener.token",
        ])
        .unwrap();
        assert_eq!(read.persona, PersonaSelection::Disabled);
        assert_eq!(
            read.access,
            MemoryAccess {
                read_scopes: vec!["work".into(), "log".into()],
                ..Default::default()
            }
        );
        let narrow = parse(&["--http", "--port=0", "--read-only", "--read-scopes=log"]).unwrap();
        assert_eq!(narrow.access.read_scopes, ["log"]);
        let normal = parse(&["--http", "--port=0"]).unwrap();
        let limited = parse(&["--http", "--port=0", "--no-forget"]).unwrap();
        assert_eq!(limited.persona, PersonaSelection::Explicit("mira".into()));
        assert_eq!(limited.access, normal.access);
        assert_eq!(limited.access.capture_scope.as_deref(), Some("log"));
        assert_eq!(limited.access.write_scope.as_deref(), Some("work"));
    }

    #[test]
    fn only_agy_uses_conversation_directories() {
        let home = tempfile::tempdir().unwrap();
        for host in ["agy", "claude-code", "gemini"] {
            let args = [
                "--home".into(),
                home.path().into(),
                format!("--host={host}").into(),
            ];
            let options = parse_options(&args, &HashMap::new(), home.path().into()).unwrap();
            assert_eq!(
                options
                    .conversations
                    .map(|c| (c.capture_source, c.meta_key)),
                (host == "agy").then_some(("agy", "antigravity.google/conversation_id"))
            );
        }
    }

    #[test]
    fn gemini_serve_uses_directory_grants_with_capture() {
        use memnive::platform::directories::DirectoryStore;

        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        let child = project.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        let access = MemoryAccess {
            read_scopes: vec!["notes".into(), "notes-log".into()],
            write_scopes: vec!["notes".into()],
            write_scope: Some("notes".into()),
            capture_scope: Some("notes-log".into()),
        };
        let revision = store.upsert(None, &project, true, &access).unwrap();
        let agy_args = vec!["--home".into(), home.path().into(), "--host=agy".into()];
        assert_eq!(
            parse_options(&agy_args, &HashMap::new(), child.clone())
                .unwrap()
                .access,
            access
        );
        let args = vec!["--home".into(), home.path().into(), "--host=gemini".into()];
        let environment = HashMap::from([
            (READ_SCOPES.into(), "foreign".into()),
            (WRITE_SCOPES.into(), "foreign".into()),
            (DEFAULT_SCOPE.into(), "foreign".into()),
            ("CLAUDE_PROJECT_DIR".into(), home.path().into()),
        ]);
        let resolved = parse_options(&args, &environment, child.clone()).unwrap();
        assert!(resolved.has_hooks);
        assert_eq!(resolved.project_path, child);
        assert_eq!(resolved.access, access);
        assert_eq!(resolved.connection, "directory");
        store
            .upsert(Some(&revision), &child, false, &access)
            .unwrap();
        for directory in [child, home.path().into()] {
            let resolved = parse_options(&args, &environment, directory).unwrap();
            assert_eq!(resolved.access, MemoryAccess::default());
        }
        for flag in [
            "--read-scopes=foreign",
            "--capture-scope=logs",
            "--admin",
            "--connection=foreign",
        ] {
            let mut args = args.clone();
            args.push(flag.into());
            assert!(parse_options(&args, &environment, project.clone()).is_err());
        }
    }
    #[test]
    fn claude_serve_ignores_inherited_grants_and_rejects_access_overrides() {
        use memnive::platform::directories::DirectoryStore;
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let base = vec![
            OsString::from("--home"),
            home.path().into(),
            "--host=claude-code".into(),
        ];
        let access = MemoryAccess {
            read_scopes: vec!["common".into(), "common-log".into()],
            write_scopes: vec!["common".into()],
            write_scope: Some("common".into()),
            capture_scope: Some("common-log".into()),
        };
        let store = DirectoryStore::for_home(home.path()).unwrap();
        let revision = store.upsert(None, &project, true, &access).unwrap();
        let mut environment = HashMap::from([
            ("MEMNIVE_READ_SCOPES".into(), "forbidden".into()),
            ("MEMNIVE_WRITE_SCOPES".into(), "forbidden".into()),
            ("MEMNIVE_DEFAULT_SCOPE".into(), "forbidden".into()),
            (
                "CLAUDE_PROJECT_DIR".into(),
                project.to_str().unwrap().into(),
            ),
        ]);
        let options = parse_options(&base, &environment, home.path().into()).unwrap();
        assert_eq!(options.access, access);
        #[cfg(unix)]
        assert_eq!(
            options.project_path,
            std::fs::canonicalize(&project).unwrap()
        );
        #[cfg(windows)]
        assert_eq!(options.project_path, project);
        assert_eq!(options.connection, "directory");
        for flag in [
            "--read-scopes=common",
            "--write-scopes=common",
            "--default-scope=common",
            "--capture-scope=logs",
            "--admin",
            "--connection=other",
            "--host=codex",
        ] {
            let mut args = base.clone();
            args.push(flag.into());
            assert!(
                parse_options(&args, &environment, home.path().into()).is_err(),
                "{flag}"
            );
        }
        store
            .upsert(Some(&revision), &project, false, &access)
            .unwrap();
        assert_eq!(
            parse_options(&base, &environment, home.path().into())
                .unwrap()
                .access,
            MemoryAccess::default()
        );
        std::fs::write(home.path().join(".memnive/directories.v1.json"), "{}").unwrap();
        assert_eq!(
            parse_options(&base, &environment, home.path().into())
                .unwrap()
                .access,
            MemoryAccess::default()
        );
        std::fs::remove_file(home.path().join(".memnive/directories.v1.json")).unwrap();
        assert_eq!(
            parse_options(&base, &environment, home.path().into())
                .unwrap()
                .access,
            MemoryAccess::default()
        );
        environment.remove("CLAUDE_PROJECT_DIR");
        let options = parse_options(&base, &environment, home.path().into()).unwrap();
        assert_eq!(options.project_path, home.path());
        assert_eq!(options.access, MemoryAccess::default());
    }

    #[test]
    fn access_is_deny_by_default_and_flags_override_environment() {
        let directory = std::env::current_dir().unwrap();
        let base = [OsString::from("--home"), directory.clone().into_os_string()];
        assert!(
            !parse_options(&base, &HashMap::new(), directory.clone())
                .unwrap()
                .admin
        );
        let mut administrative = base.to_vec();
        administrative.push("--admin".into());
        assert!(
            parse_options(&administrative, &HashMap::new(), directory.clone())
                .unwrap()
                .admin
        );
        assert_eq!(
            parse_options(&base, &HashMap::new(), directory.clone())
                .unwrap()
                .access,
            MemoryAccess::default()
        );
        let environment = HashMap::from([
            ("MEMNIVE_READ_SCOPES".into(), " common ,private".into()),
            ("MEMNIVE_WRITE_SCOPES".into(), "common".into()),
            ("MEMNIVE_CAPTURE_SCOPE".into(), "private".into()),
        ]);
        let mut args = base.to_vec();
        let settings = parse_options(&args, &environment, directory.clone()).unwrap();
        assert_eq!(settings.access.write_scope.as_deref(), Some("common"));
        assert_eq!(settings.access.capture_scope.as_deref(), Some("private"));
        let mut explicit_empty = base.to_vec();
        explicit_empty.extend([
            "--capture-scope=".into(),
            "--read-scopes=".into(),
            "--write-scopes=".into(),
        ]);
        assert_eq!(
            parse_options(&explicit_empty, &environment, directory.clone())
                .unwrap()
                .access,
            MemoryAccess::default()
        );

        args.extend(["--read-scopes".into(), "private".into()]);
        assert!(parse_options(&args, &environment, directory).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_selected_host_reads_its_variables_as_utf8() {
        use std::os::unix::ffi::OsStringExt;

        let directory = std::env::current_dir().unwrap();
        let base = [OsString::from("--home"), directory.clone().into_os_string()];
        let invalid = OsString::from_vec(vec![0xff]);
        let environment = HashMap::from([("MEMNIVE_READ_SCOPES".into(), invalid.clone())]);

        assert_eq!(
            parse_options(&base, &environment, directory.clone())
                .err()
                .as_deref(),
            Some("MEMNIVE_READ_SCOPES must be UTF-8")
        );
        let mut args = base.to_vec();
        args.push("--read-scopes=common".into());
        assert!(parse_options(&args, &environment, directory.clone()).is_ok());

        let mut args = base.to_vec();
        args.push("--host=claude-code".into());
        assert!(parse_options(&args, &environment, directory.clone()).is_ok());
        let mut environment = environment;
        environment.insert("CLAUDE_PROJECT_DIR".into(), invalid);
        assert_eq!(
            parse_options(&args, &environment, directory)
                .err()
                .as_deref(),
            Some("CLAUDE_PROJECT_DIR must be UTF-8")
        );
    }
}
