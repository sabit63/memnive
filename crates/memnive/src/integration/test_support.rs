//! CLI fixtures and temporary-home inputs for integration tests.
use super::*;

tokio::task_local! {
    pub(super) static CLAUDE_MCP_TIMEOUT_SECS: u64;
}

/// Shared behaviour of the fake `claude`: `--version`, and `mcp add-json` or
/// `mcp remove` on `<CLAUDE_CONFIG_DIR or home>/.claude.json`, with failure and
/// timeout modes read from `<home>/mode`. Both fakes outwait even the default
/// 20s deadline used by the interrupted-install test.
#[cfg(unix)]
const FAKE_CLAUDE: &str = r#"#!/usr/bin/python3
import json, os, pathlib, sys, time
home = pathlib.Path(os.environ['HOME'])
assert 'ANTHROPIC_API_KEY' not in os.environ
args = sys.argv[1:]
mode = (home/'mode').read_text() if (home/'mode').exists() else ''
if args == ['--version']:
    print('2.1.162 (Claude Code)' if mode == 'old' else '2.1.322 (Claude Code)')
    sys.exit(0)
path = pathlib.Path(os.environ.get('CLAUDE_CONFIG_DIR') or home)/'.claude.json'
value = json.loads(path.read_text()) if path.exists() else {}
servers = value.setdefault('mcpServers', {})
op = 'add' if args[:4] == ['mcp','add-json','--scope','user'] else 'remove'
assert args[4] == 'memnive' if op == 'add' else args == ['mcp','remove','memnive','--scope','user']
if mode == 'fail_'+op:
    print((home/'.claude/settings.json').read_text() if (home/'.claude/settings.json').exists() else '', file=sys.stderr)
    sys.exit(1)
def wait_for_timeout(phase):
    if mode == 'timeout_'+op+'_'+phase:
        (home/'waiting').write_text(phase)
        time.sleep(21)
wait_for_timeout('before')
if op == 'add': servers['memnive'] = json.loads(args[5])
else: servers.pop('memnive', None)
path.parent.mkdir(parents=True,exist_ok=True)
path.write_text(json.dumps(value))
wait_for_timeout('after')
"#;

/// The same fake for Windows, run by node through an npm-style `claude.cmd`
/// that, like npm's, starts node by bare name from PATH. It finds its home the way Claude Code does, through `os.homedir()`, so it
/// writes under the test home only when USERPROFILE is passed. Without the
/// marker file it refuses to write, so a regression cannot reach a real profile.
#[cfg(windows)]
const FAKE_CLAUDE: &str = r#"const fs = require('fs'), os = require('os'), path = require('path');
const home = os.homedir();
if (!fs.existsSync(path.join(home, '.memnive-test-home'))) {
  console.error('not the test home: ' + home);
  process.exit(3);
}
if ('ANTHROPIC_API_KEY' in process.env) process.exit(4);
const sleep = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
const args = process.argv.slice(2);
const modeFile = path.join(home, 'mode');
const mode = fs.existsSync(modeFile) ? fs.readFileSync(modeFile, 'utf8') : '';
if (args.length === 1 && args[0] === '--version') {
  if (mode === 'background_version') {
    // A helper that outlives the CLI and keeps its output pipes open. Without
    // `detached`, node would end it on exit through its own job.
    const later = 'setTimeout(() => require("fs").writeFileSync(process.argv[1], "late"), 5000)';
    require('child_process').spawn(process.execPath, ['-e', later, path.join(home, 'late-write')], {
      stdio: 'inherit',
      detached: true,
    });
  }
  if (mode === 'detached_version') {
    // A helper left running on purpose, holding none of the CLI's pipes.
    const later = 'setTimeout(() => require("fs").writeFileSync(process.argv[1], "late"), 1500)';
    require('child_process').spawn(process.execPath, ['-e', later, path.join(home, 'late-write')], {
      stdio: 'ignore',
      detached: true,
    }).unref();
  }
  if (mode === 'slow_version') {
    sleep(5000);
    fs.writeFileSync(path.join(home, 'late-write'), 'after the timeout');
  }
  console.log(mode === 'old' ? '2.1.162 (Claude Code)' : '2.1.322 (Claude Code)');
  process.exit(0);
}
const file = path.join(process.env.CLAUDE_CONFIG_DIR || home, '.claude.json');
const value = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {};
value.mcpServers = value.mcpServers || {};
const op = args.slice(0, 4).join(' ') === 'mcp add-json --scope user' ? 'add' : 'remove';
if (op === 'add' ? args[4] !== 'memnive' : args.join(' ') !== 'mcp remove memnive --scope user') {
  console.error('unexpected arguments ' + JSON.stringify(args));
  process.exit(5);
}
if (mode === 'fail_' + op) {
  const settings = path.join(home, '.claude', 'settings.json');
  console.error(fs.existsSync(settings) ? fs.readFileSync(settings, 'utf8') : '');
  process.exit(1);
}
function waitForTimeout(phase) {
  if (mode === 'timeout_' + op + '_' + phase) {
    fs.writeFileSync(path.join(home, 'waiting'), phase);
    sleep(21000);
  }
}
waitForTimeout('before');
if (op === 'add') value.mcpServers.memnive = JSON.parse(args[5]);
else delete value.mcpServers.memnive;
fs.mkdirSync(path.dirname(file), { recursive: true });
fs.writeFileSync(file, JSON.stringify(value));
waitForTimeout('after');
"#;

/// Writes the fake `claude` into `<home>/bin` and returns that directory.
pub(crate) fn fake_claude(home: &std::path::Path) -> std::path::PathBuf {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = bin.join("claude");
        std::fs::write(&path, FAKE_CLAUDE).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    {
        std::fs::write(bin.join("claude.js"), FAKE_CLAUDE).unwrap();
        // cmd.exe reads batch files in the OEM code page, so the shim names no
        // absolute path: node comes from PATH (see fake_path) and the script
        // from the shim's own directory.
        std::fs::write(bin.join("claude.cmd"), "@node \"%~dp0claude.js\" %*\r\n").unwrap();
        std::fs::write(home.join(".memnive-test-home"), "").unwrap();
    }
    bin
}

/// The directory of the node that runs the Windows fake.
#[cfg(windows)]
pub(crate) fn node_directory() -> std::path::PathBuf {
    static NODE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    NODE.get_or_init(|| {
        let output = std::process::Command::new("node")
            .args(["-p", "process.execPath"])
            .output()
            .expect("the Windows Claude tests need node on PATH");
        assert!(output.status.success(), "node failed: {output:?}");
        let node = std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
        node.parent().unwrap().to_owned()
    })
    .clone()
}

/// PATH for running the fake: its directory, then node's on Windows.
pub(crate) fn fake_path(bin: &std::path::Path) -> String {
    #[cfg(windows)]
    let path = std::env::join_paths([bin.to_owned(), node_directory()]).unwrap();
    #[cfg(not(windows))]
    let path = bin.as_os_str().to_owned();
    path.into_string().unwrap()
}

/// Windows passes PATH as `Path` from a shell started from Explorer, which
/// the lookup must accept.
pub(crate) fn path_variable() -> &'static str {
    if cfg!(windows) { "Path" } else { "PATH" }
}

pub(crate) fn claude_task(home: &std::path::Path) -> super::Input {
    let bin = fake_claude(home);
    super::Input {
        operation: "admin.integration.add".into(),
        request: uuid::Uuid::now_v7(),
        input: json!({"adapterId":"claude-code","components":["mcp","hook","instructions"]}),
        records: vec![],
        catalog_before: None,
        catalog: home.join("data/integrations.v1.json"),
        files: super::Files {
            home: home.into(),
            environment: BTreeMap::from([
                (path_variable().into(), fake_path(&bin)),
                ("ANTHROPIC_API_KEY".into(), "never-forward".into()),
            ]),
        },
        now: 0,
    }
}

/// Windows starts only a native memnive.exe for stdio, never a .cmd shim.
pub(crate) fn fake_mcp_server(bin: &Path) -> PathBuf {
    let program = bin.join(format!("memnive{}", std::env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/common/integration_mcp.rs");
    let result =
        std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(source)
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap();
    assert!(
        result.success(),
        "compiling mock MCP server failed: {result}"
    );
    program
}
