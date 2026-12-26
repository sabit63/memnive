import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmod,
  copyFile,
  cp,
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  realpath,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { promisify } from "node:util";
import test, { after, before } from "node:test";
import {
  packageArchive,
  writeInstallers,
  targets,
  assertBinaryTarget,
} from "../../scripts/package-release.mjs";
import { windowsPowerShell } from "../../scripts/windows-powershell.mjs";

const enabled = Boolean(process.env.MEMNIVE_RUST_TEST_BINARY);
const root = resolve(import.meta.dirname, "../..");
const binary = resolve(
  process.env.MEMNIVE_RUST_TEST_BINARY ??
    join(
      root,
      "target/debug",
      process.platform === "win32" ? "memnive.exe" : "memnive",
    ),
);
const target = `${process.platform}-${process.arch}`;
const filename = `memnive-${target}${process.platform === "win32" ? ".exe" : ""}`;
const desktopFilename = `memnive-desktop-${target}${process.platform === "win32" ? ".exe" : ""}`;
const run = promisify(execFile);
const repository = "synthetic/memnive";
const installRepository = ["--repository", repository];
let temporary, version, tools, first, second, failedRelease;
const homes = [];
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
async function changeLastByte(path) {
  const bytes = await readFile(path);
  bytes[bytes.length - 1] ^= 1;
  await writeFile(path, bytes);
}
async function home() {
  const path = await mkdtemp(join(temporary, "home-"));
  homes.push(path);
  await mkdir(join(path, "project"));
  for (const folder of [path, join(path, "project")]) {
    await mkdir(join(folder, ".codex"), { mode: 0o700 });
    await writeFile(
      join(folder, ".codex/config.toml"),
      'model = "synthetic"\n',
    );
  }
  return path;
}
function receiptPath(home) {
  return process.platform === "win32"
    ? join(home, "AppData/Local/Memnive/install-receipt.v2.json")
    : join(home, ".local/share/memnive/install-receipt.v2.json");
}
function shimPath(home) {
  return process.platform === "win32"
    ? join(home, "AppData/Local/Memnive/bin/memnive.cmd")
    : join(home, ".local/bin/memnive");
}
function environment(home, node = false) {
  const env = {
    ...process.env,
    HOME: home,
    USERPROFILE: home,
    PATH: node ? `${tools}${delimiter}${dirname(process.execPath)}` : tools,
  };
  for (const name of [
    "XDG_DATA_HOME",
    "XDG_BIN_HOME",
    "LOCALAPPDATA",
    "MEMNIVE_HOME",
    "MEMNIVE_NO_INSTALL_REFRESH",
    "MEMNIVE_NO_UPDATE_CHECK",
    "DO_NOT_TRACK",
  ])
    delete env[name];
  return env;
}
async function command(
  home,
  args,
  {
    status = 0,
    executable = binary,
    node = false,
    json = true,
    env = {},
    stderr,
  } = {},
) {
  let result;
  try {
    result = await run(executable, [...args, "--home", home], {
      env: { ...environment(home, node), ...env },
      cwd: join(home, "project"),
      timeout: 90_000,
      maxBuffer: 8 * 1024 * 1024,
    });
    result.code = 0;
  } catch (error) {
    result = error;
  }
  assert.equal(
    result.code,
    status,
    `command ${args.join(" ")}\nstdout=${result.stdout}\nstderr=${result.stderr}`,
  );
  if (stderr) assert.match(result.stderr, stderr);
  return json ? JSON.parse(result.stdout) : result.stdout;
}
async function installRuntime(
  home,
  directory,
  extra = [],
  status = 0,
  node = false,
) {
  return command(
    home,
    ["__install-runtime", "--release", directory, ...extra, "--json"],
    { status, node },
  );
}
function previewRelease(input, output) {
  const archive = packageArchive({
    binary: join(input, filename),
    desktop: join(input, desktopFilename),
    output,
    preview: true,
  });
  writeInstallers({ output, repository, preview: true });
  execFileSync("tar", ["-xzf", archive], { cwd: output });
}
before(async () => {
  if (!enabled) return;
  temporary = await mkdtemp(
    join(process.platform === "win32" ? tmpdir() : "/tmp", "mn-release-"),
  );
  version = execFileSync(binary, ["--version"], { encoding: "utf8" }).trim();
  const input = join(temporary, "input");
  await mkdir(input);
  await copyFile(binary, join(input, filename));
  const desktopSource = join(temporary, "synthetic-desktop.rs");
  await writeFile(
    desktopSource,
    'fn main(){let mut args=std::env::args().skip(1);assert_eq!(args.next().as_deref(),Some("--home"));let home=args.next().unwrap();assert!(args.next().is_none());std::fs::write(std::path::Path::new(&home).join("synthetic-desktop-started"),b"started").unwrap();}\n',
  );
  const packaged = async (name, desktop) => {
    execFileSync("rustc", [
      "--edition=2024",
      "--crate-name",
      desktop,
      desktopSource,
      "-o",
      join(input, desktopFilename),
    ]);
    const output = join(temporary, name);
    previewRelease(input, output);
    return output;
  };
  const manifest = (output) =>
    readFile(join(output, "memnive-binary-manifest.v2.json"), "utf8");
  second = await packaged("release-b", "synthetic_desktop_b");
  first = await packaged("release-a", "synthetic_desktop");
  assert.notEqual(await manifest(first), await manifest(second));
  const repeated = join(temporary, "release-a-repeated");
  previewRelease(input, repeated);
  assert.equal(await manifest(repeated), await manifest(first));
  tools = join(temporary, "tools");
  await mkdir(tools);
  if (process.platform !== "win32") {
    for (const name of [
      "awk",
      "uname",
      "shasum",
      "tar",
      "gzip",
      "mktemp",
      "rm",
      "mkdir",
      "cp",
      "chmod",
    ]) {
      const path = execFileSync("/usr/bin/which", [name], {
        encoding: "utf8",
      }).trim();
      await symlink(path, join(tools, name));
    }
    await copyFile(
      join(root, "scripts/rust-cli-codex.py"),
      join(tools, "codex"),
    );
    await chmod(join(tools, "codex"), 0o700);
  } else {
    const python = execFileSync("where.exe", ["python.exe"], {
      encoding: "utf8",
    })
      .trim()
      .split(/\r?\n/u)[0];
    await copyFile(
      join(root, "scripts/rust-cli-codex.py"),
      join(tools, "codex.py"),
    );
    await writeFile(
      join(tools, "codex.cmd"),
      `@echo off\r\n"${python}" "${join(tools, "codex.py")}" %*\r\n`,
    );
    tools = `${tools};${join(process.env.SystemRoot, "System32")}`;
  }
  const inputFailed = join(temporary, "input-failed");
  await mkdir(inputFailed);
  await copyFile(
    join(input, desktopFilename),
    join(inputFailed, desktopFilename),
  );
  const source = join(temporary, "fail-start.rs");
  const probe = JSON.parse(
    execFileSync(binary, ["__probe"], { encoding: "utf8" }).trim(),
  );
  await writeFile(
    source,
    `fn main() {
        // Packaging calls --version outside the isolated Worker environment.
        let home = || {
            let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            std::path::PathBuf::from(std::env::var_os(key).expect("missing test home"))
        };
        match std::env::args().nth(1).as_deref() {
            Some("--version") => println!("{}", ${JSON.stringify(version)}),
            Some("__probe") => {
                if let Some(previous) = std::env::var_os("MEMNIVE_TEST_PREVIOUS_WORKER") {
                    let output = std::process::Command::new(previous)
                        .args(["worker", "start", "--yes", "--json", "--home"])
                        .arg(home())
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "{output:?}");
                }
                println!("{}", ${JSON.stringify(JSON.stringify(probe))});
            }
            Some("worker") => {
                if let Some(journal) = std::env::var_os("MEMNIVE_TEST_UPDATE_JOURNAL") {
                    std::fs::copy(journal, home().join("startup-journal.json")).unwrap();
                }
                println!("{}", r#"{"outcome":"error"}"#);
                std::process::exit(1);
            }
            _ => std::process::exit(1),
        }
    }\n`,
  );
  execFileSync("rustc", [
    "--edition=2024",
    "--crate-name",
    "synthetic_fail_start",
    source,
    "-o",
    join(inputFailed, filename),
  ]);
  failedRelease = join(temporary, "release-failed-start");
  previewRelease(inputFailed, failedRelease);
});
after(async () => {
  if (!enabled) return;
  for (const path of homes) {
    await command(path, ["uninstall", "--purge", "--yes"], {
      json: false,
    }).catch(async () => {
      await command(path, ["worker", "stop", "--yes", "--json"]).catch(
        () => {},
      );
    });
  }
  if (temporary)
    await rm(temporary, {
      recursive: true,
      force: true,
      ...(process.platform === "win32"
        ? { maxRetries: 10, retryDelay: 100 }
        : {}),
    });
});

test(
  "update requires a release receipt and initial runtime installation requires a repository",
  { skip: !enabled },
  async () => {
    const path = await home();
    const update = await command(path, ["update", "--check", "--json"], {
      status: 78,
    });
    assert.equal(update.command, "update");
    assert.match(update.issues[0].message, /install\.sh --local/u);
    const install = await installRuntime(path, first, ["--dry-run"], 64);
    assert.match(
      install.issues[0].message,
      /--repository <owner\/name> is required/u,
    );
    await assert.rejects(readFile(receiptPath(path)), { code: "ENOENT" });
  },
);

async function syntheticGh(source, path) {
  const ghSource = join(source, "gh.rs");
  const ghDirectory = join(source, "gh");
  await mkdir(ghDirectory);
  await writeFile(
    ghSource,
    `
    fn main() {
        let source = std::path::Path::new(${JSON.stringify(source)});
        let args: Vec<_> = std::env::args().skip(1).collect();
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        match args.as_slice() {
            ["release", "view", "--repo", "github.com/${repository}", "--json", "tagName", "--jq", ".tagName"] => {
                print!("{}", std::fs::read_to_string(source.join("latest")).unwrap());
            }
            ["release", "download", tag, "--repo", "github.com/${repository}", "--pattern", file, "--output", output] => {
                std::fs::copy(source.join(tag).join(file), output).unwrap();
                let settings = std::path::Path::new(${JSON.stringify(path)}).join(".memnive");
                if *file == "SHA256SUMS" && settings.join("serving").exists() {
                    std::fs::rename(settings.join("serving"), settings.join("worker.v1.json")).unwrap();
                }
            }
            _ => panic!("unexpected gh arguments: {args:?}"),
        }
    }
  `,
  );
  execFileSync("rustc", [
    "--edition=2024",
    "--crate-name",
    "synthetic_gh",
    ghSource,
    "-o",
    join(ghDirectory, process.platform === "win32" ? "gh.exe" : "gh"),
  ]);
  return ghDirectory;
}

test(
  "local update records its checkout and switches to the same GitHub version",
  { skip: !enabled },
  async () => {
    const path = await home();
    const source = join(temporary, "equal-source");
    const latest = join(source, "latest");
    const assets = join(source, `v${version}`);
    await cp(first, assets, { recursive: true });
    const gh = await syntheticGh(source, path);
    const windows = process.platform === "win32";
    const env = {
      PATH: [gh, tools, dirname(process.execPath)].join(delimiter),
    };
    if (!windows) {
      await symlink("/bin/sh", join(gh, "sh"));
      await symlink("/usr/bin/dirname", join(gh, "dirname"));
    }
    for (const tool of ["pnpm", "cargo"]) {
      await writeFile(
        join(gh, windows ? `${tool}.cmd` : tool),
        windows ? "@exit /b 1\r\n" : "#!/bin/sh\nexit 1\n",
        { mode: 0o700 },
      );
    }
    const update = (args, status = 0) =>
      command(path, ["update", ...args, "--json"], { env, status });
    const data = dirname(receiptPath(path));
    const records = join(data, "local-install.v1.json");
    const initial = (
      await installRuntime(path, first, [...installRepository, "--yes"])
    ).data.receipt;
    const missing = await update(["--local"], 78);
    assert.match(missing.issues[0].message, /--local <DIR>/u);

    // Reuse packaged binaries while exercising both checkout and generated installers.
    const checkout = join(path, "project", "local checkout");
    const scripts = join(checkout, "scripts");
    await mkdir(scripts, { recursive: true });
    await mkdir(join(checkout, "crates/memnive"), { recursive: true });
    await writeFile(join(checkout, "package.json"), "{}");
    await writeFile(join(checkout, "crates/memnive/Cargo.toml"), "");
    await writeFile(
      join(checkout, "Cargo.toml"),
      `[workspace.package]\nversion = "${version}"\n`,
    );
    for (const name of [
      "install.sh",
      "install.ps1",
      "scripts/install-local.mjs",
      "scripts/windows-powershell.mjs",
    ])
      await copyFile(join(root, name), join(checkout, name));
    await writeFile(
      join(scripts, "native-build.mjs"),
      `export const buildNativeBinaries = () => ({ binary: ${JSON.stringify(binary)} });`,
    );
    await writeFile(
      join(scripts, "package-release.mjs"),
      `import { cpSync } from "node:fs";
       export const packageArchive = ({output}) => cpSync(${JSON.stringify(second)}, output, {recursive:true});
       export const writeInstallers = () => {};`,
    );
    const dry = await update(["--local", "local checkout", "--dry-run"]);
    assert.equal(dry.data.outcome, "planned");
    assert.equal(dry.data.refresh, null);
    await assert.rejects(readFile(records), { code: "ENOENT" });
    const built = await update(["--local=local checkout", "--yes"]);
    assert.equal(built.data.outcome, "applied");
    assert.equal(built.data.installedVersion, version);
    assert.equal(built.data.refresh.command, "install");
    const local = built.data.installer.data.receipt;
    assert.deepEqual(Object.keys(local.current), Object.keys(initial.current));
    assert.deepEqual(JSON.parse(await readFile(records)), {
      [local.current.releaseId]: await realpath(checkout),
    });
    assert.equal(
      (await update(["--local", "--dry-run"])).data.outcome,
      "planned",
    );
    await writeFile(latest, "v0.0.0");
    assert.equal((await update(["--check"])).data.updateAvailable, false);
    assert.match((await update(["--yes"], 78)).issues[0].message, /older/u);
    await writeFile(latest, `v${version}`);
    assert.equal((await update(["--check"])).data.updateAvailable, true);
    const script = join(assets, windows ? "install.ps1" : "install.sh");
    const original = await readFile(script);
    await writeFile(script, "damaged installer");
    assert.match(
      (await update([version, "--yes"], 78)).issues[0].message,
      /Checksum failed/u,
    );
    await writeFile(script, original);
    assert.equal(
      (await update([version, "--dry-run"])).data.outcome,
      "planned",
    );
    const switched = await update(["--yes"]);
    assert.equal(switched.data.outcome, "applied");
    assert.equal(switched.data.refresh.command, "install");
    assert.deepEqual(
      switched.data.installer.data.receipt.current,
      initial.current,
    );
    assert.equal((await update(["--check"])).data.updateAvailable, false);
    assert.equal((await update([version, "--yes"])).data.outcome, "unchanged");
    await update(["--local"], 78);
    await writeFile(
      join(data, "runtime-update.v2.json"),
      JSON.stringify({
        schemaVersion: 2,
        before: local,
        commandBefore: local.current.command,
        after: switched.data.installer.data.receipt,
        wasRunning: false,
      }),
    );
    assert.equal(
      (await update(["--recover", "--yes"])).data.outcome,
      "recovered",
    );
    assert.equal(
      (await update(["--local", "--dry-run"])).data.outcome,
      "planned",
    );
    assert.equal((await update([version, "--yes"])).data.outcome, "applied");
    await update(["--rollback", "--yes"]);
    assert.equal(
      (await update(["--local", "--yes"])).data.outcome,
      "unchanged",
    );
    assert.equal((await update(["--check"])).data.updateAvailable, true);
    await command(path, ["uninstall", "--yes"], { json: false });
    await assert.rejects(readFile(records), { code: "ENOENT" });
  },
);

test(
  "update switches release versions and launches refresh from the active slot",
  { skip: !enabled },
  async () => {
    const path = await home();
    const source = join(temporary, "update-source");
    const newer = `${Number(version.split(".")[0]) + 1}.0.0`;
    const latest = join(source, "latest");
    const oldAssets = join(source, `v${version}`);
    const newAssets = join(source, `v${newer}`);
    await mkdir(source);
    await cp(first, oldAssets, { recursive: true });
    await writeFile(latest, `v${newer}\n`);

    const input = join(temporary, "update-input");
    await mkdir(input);
    await copyFile(
      join(temporary, "input", desktopFilename),
      join(input, desktopFilename),
    );
    const fixture = join(temporary, "update-runtime.rs");
    const refreshed = join(path, "new-runtime-refreshed");
    // Use the real CLI for activation and refresh. The second version reports
    // a distinct version and records when its own executable runs refresh.
    await writeFile(
      fixture,
      `
    fn main() {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if args.first().is_some_and(|arg| arg == "--version") {
            println!("{}", ${JSON.stringify(newer)});
            return;
        }
        if let [install, refresh, ..] = args.as_slice()
            && install == "install" && refresh == "--refresh"
        {
            std::fs::write(${JSON.stringify(refreshed)}, "new executable").unwrap();
        }
        let status = std::process::Command::new(${JSON.stringify(binary)}).args(args).status().unwrap();
        std::process::exit(status.code().unwrap_or(70));
    }
  `,
    );
    execFileSync("rustc", [
      "--edition=2024",
      "--crate-name",
      "synthetic_update_runtime",
      fixture,
      "-o",
      join(input, filename),
    ]);
    previewRelease(input, newAssets);

    const installed = (
      await installRuntime(path, first, [...installRepository, "--yes"])
    ).data.receipt;
    assert.equal(installed.repository, repository);
    const ghDirectory = await syntheticGh(source, path);
    const env = { PATH: `${ghDirectory}${delimiter}${tools}` };
    if (process.platform !== "win32") {
      const project = join(path, "project");
      const marker = join(path, "fake-awk-ran");
      await writeFile(
        join(project, "awk"),
        `#!/bin/sh\nprintf called > '${marker}'\nexec /usr/bin/awk "$@"\n`,
      );
      await chmod(join(project, "awk"), 0o700);
      env.PATH = `.${delimiter}${env.PATH}`;
    }
    const update = (args, options = {}) =>
      command(path, ["update", ...args, "--json"], { env, ...options });
    const receipt = () => readFile(receiptPath(path));
    const originalReceipt = await receipt();
    const originalShim = await readFile(shimPath(path));
    const settings = join(path, ".memnive");
    const originalSettings = (await readdir(settings)).sort();
    const settingsAfterCheck = [
      ...originalSettings,
      "update-check.v1.json",
      "update-check.v1.lock",
    ].sort();
    const assertNoChange = async () => {
      assert.deepEqual(await receipt(), originalReceipt);
      assert.deepEqual(await readFile(shimPath(path)), originalShim);
      assert.deepEqual((await readdir(settings)).sort(), settingsAfterCheck);
      const cache = JSON.parse(
        await readFile(join(settings, "update-check.v1.json"), "utf8"),
      );
      assert.equal(cache.latest, newer);
      assert.ok(Number.isSafeInteger(cache.lastAttemptAt));
      assert.ok(cache.lastSuccessAt >= cache.lastAttemptAt);
      await assert.rejects(readFile(refreshed), { code: "ENOENT" });
    };

    const check = await update(["--check"]);
    assert.equal(check.command, "update");
    assert.equal(check.data.currentVersion, version);
    assert.equal(check.data.targetVersion, newer);
    assert.equal(check.data.updateAvailable, true);
    assert.equal(check.data.installer, null);
    assert.equal(check.data.refresh, null);
    await assertNoChange();

    const unchanged = await update([`v${version}`, "--yes"]);
    assert.equal(unchanged.data.outcome, "unchanged");
    assert.equal(unchanged.data.installer, null);
    assert.equal(unchanged.data.refresh.command, "install");
    assert.equal(
      unchanged.data.refresh.outcome,
      "ok",
      JSON.stringify(unchanged.data.refresh),
    );
    assert.deepEqual(unchanged.data.refresh.data, []);
    await assertNoChange();

    const planned = await update(["--dry-run"]);
    assert.equal(planned.data.installer.data.outcome, "planned");
    assert.equal(planned.data.refresh, null);
    await assertNoChange();

    const rejectedRepo = await installRuntime(
      path,
      newAssets,
      ["--repository", "other/repo", "--yes"],
      64,
    );
    assert.match(
      rejectedRepo.issues[0].message,
      /does not match the repository/u,
    );
    await assertNoChange();

    const payload = join(newAssets, `memnive-${newer}-${target}.tar.gz`);
    await changeLastByte(payload);
    const installerFailed = await update(["--yes"], {
      status: 78,
      stderr: /checksum failed/iu,
    });
    assert.equal(installerFailed.command, "update");
    assert.equal(installerFailed.outcome, "error");
    assert.equal(installerFailed.data.refresh, null);
    await assertNoChange();
    await changeLastByte(payload);

    const updated = await update(["--yes"]);
    assert.equal(updated.outcome, "ok");
    assert.equal(updated.data.currentVersion, version);
    assert.equal(updated.data.installedVersion, newer);
    assert.equal(updated.data.installer.data.outcome, "applied");
    assert.equal(updated.data.refresh.command, "install");
    assert.equal(updated.data.refresh.outcome, "ok");
    assert.equal(await readFile(refreshed, "utf8"), "new executable");
    if (process.platform !== "win32")
      await assert.rejects(readFile(join(path, "fake-awk-ran")), {
        code: "ENOENT",
      });
    const updatedReceipt = await receipt();
    assert.equal(JSON.parse(updatedReceipt).current.version, newer);
    assert.equal(JSON.parse(updatedReceipt).previous.version, version);

    await writeFile(latest, `v${version}\n`);
    const older = await update(["--check"]);
    assert.equal(older.data.updateAvailable, false);
    const rejectedDowngrade = await update(["--yes"], { status: 78 });
    assert.match(
      rejectedDowngrade.issues[0].message,
      /latest release .* is older/u,
    );
    assert.deepEqual(await receipt(), updatedReceipt);

    const worker = join(settings, "worker.v1.json");
    const stagedWorker = join(settings, "serving");
    const activeShim = await readFile(shimPath(path));
    await writeFile(
      stagedWorker,
      JSON.stringify({ schemaVersion: 1, listenPort: 47321 }),
      { mode: 0o600 },
    );
    if (process.platform === "win32") {
      // Match the protected, owner-only DACL used for Worker settings.
      const shell = windowsPowerShell();
      execFileSync(
        shell.executable,
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          "$ErrorActionPreference = 'Stop'; Set-Acl -LiteralPath serving -AclObject (Get-Acl -LiteralPath update-check.v1.json)",
        ],
        { cwd: settings, env: shell.env },
      );
    }
    const blocked = await update([`v${version}`, "--yes"], { status: 78 });
    assert.match(blocked.issues[0].message, /remote serve --off/u);
    assert.deepEqual(await receipt(), updatedReceipt);
    assert.deepEqual(await readFile(shimPath(path)), activeShim);
    const recoveryJournal = join(
      dirname(receiptPath(path)),
      "runtime-update.v2.json",
    );
    await writeFile(
      recoveryJournal,
      JSON.stringify({
        schemaVersion: 2,
        before: installed,
        commandBefore: installed.current.command,
        after: JSON.parse(updatedReceipt),
        wasRunning: false,
      }),
    );
    const blockedRecovery = await update(["--recover", "--yes"], {
      status: 78,
    });
    assert.match(blockedRecovery.issues[0].message, /remote serve --off/u);
    assert.deepEqual(await receipt(), updatedReceipt);
    await rm(recoveryJournal);
    await rm(worker);

    if (process.platform !== "win32") {
      const replacement = join(settings, "joined");
      await writeFile(
        replacement,
        JSON.stringify({
          schemaVersion: 1,
          upstream: {
            host: "localhost",
            port: 47321,
            registrationId: "01900000-0000-7000-8000-000000000000",
            token: "a".repeat(64),
          },
        }),
        { mode: 0o600 },
      );
      const { stdout } = await run("python3", [
        join(root, "scripts/rust-cli-wizard.py"),
        binary,
        path,
        join(path, "project"),
        JSON.stringify({
          args: ["update", "--rollback"],
          env,
          term: "dumb",
          answers: [
            [
              "activate this verified runtime",
              { keys: "y\n", replace: [replacement, worker] },
            ],
          ],
        }),
      ]);
      const result = JSON.parse(stdout);
      assert.equal(result.status, 78, result.output);
      assert.match(result.output, /remote leave/u);
      assert.deepEqual(await receipt(), updatedReceipt);
      assert.deepEqual(await readFile(shimPath(path)), activeShim);
      await rm(worker);
    }

    const inventory = join(settings, "integrations.v1.json");
    await writeFile(inventory, "invalid inventory");
    const downgrade = await update([`v${version}`, "--yes"]);
    assert.equal(downgrade.outcome, "ok");
    assert.equal(downgrade.data.installedVersion, version);
    assert.equal(downgrade.data.refresh.outcome, "error");
    assert.ok(
      downgrade.issues.some(
        (issue) =>
          issue.severity === "warning" &&
          issue.remediationCommand === "memnive install" &&
          issue.message.includes("memnive install manually"),
      ),
    );
    assert.equal(JSON.parse(await receipt()).current.version, version);
    await rm(inventory);

    await rm(refreshed);
    const optedOut = await update([newer, "--yes"], {
      env: { ...env, MEMNIVE_NO_INSTALL_REFRESH: "1" },
    });
    assert.equal(optedOut.data.installedVersion, newer);
    assert.equal(optedOut.data.refresh, null);
    assert.equal(JSON.parse(await receipt()).current.version, newer);
    await assert.rejects(readFile(refreshed), { code: "ENOENT" });
    assert.deepEqual((await readdir(settings)).sort(), settingsAfterCheck);

    const text = await command(path, ["update", version, "--yes"], {
      env,
      json: false,
    });
    assert.match(text, /Memnive .*: applied/u);
    assert.match(text, /Memnive install: ok/u);
  },
);

test(
  "release target rejects binaries built with debug assertions",
  { skip: !enabled },
  async () => {
    const fixture = join(temporary, "release-target-debug");
    await mkdir(fixture);
    const source = join(fixture, "debug-binary.rs");
    const binaryPath = join(fixture, filename);
    await writeFile(
      source,
      `fn main(){match std::env::args().nth(1).as_deref(){Some("--version")=>println!("{}",${JSON.stringify(version)}),Some("__probe")=>print!("{}",r#"{"debugAssertions":true,"dashboardHttp":true,"dashboardAssets":[{},{},{},{},{}]}"#),_=>std::process::exit(1)}}\n`,
    );
    execFileSync("rustc", [
      "--edition=2024",
      "--crate-name",
      "synthetic_debug_release",
      source,
      "-o",
      binaryPath,
    ]);
    const repositoryRoot = join(fixture, "repository");
    await mkdir(repositoryRoot);
    execFileSync("git", ["init", "-q"], { cwd: repositoryRoot });
    execFileSync(
      "git",
      ["config", "user.email", "release-test@example.invalid"],
      {
        cwd: repositoryRoot,
      },
    );
    execFileSync("git", ["config", "user.name", "Release Test"], {
      cwd: repositoryRoot,
    });
    await writeFile(join(repositoryRoot, "README.md"), "release fixture\n");
    execFileSync("git", ["add", "README.md"], { cwd: repositoryRoot });
    execFileSync("git", ["commit", "-qm", "fixture"], { cwd: repositoryRoot });
    const script = join(repositoryRoot, "scripts/package-release.mjs");
    await mkdir(dirname(script));
    await copyFile(join(root, "scripts/package-release.mjs"), script);
    const pack = () =>
      run(
        process.execPath,
        [
          script,
          "--binary",
          binaryPath,
          "--desktop",
          binaryPath,
          "--output",
          join(fixture, "output"),
        ],
        { cwd: repositoryRoot, timeout: 30_000 },
      );
    await assert.rejects(pack(), (error) =>
      error.stderr.includes(`refs/tags/v${version}^{commit}`),
    );
    execFileSync("git", ["tag", `v${version}`], { cwd: repositoryRoot });
    await assert.rejects(pack(), (error) =>
      /release builds only/iu.test(error.stderr),
    );
  },
);

test(
  "native install/update/rollback preserves memory, keys and config; failed startup restores the previous Worker",
  { skip: !enabled },
  async () => {
    const path = await home();
    const preview = await installRuntime(path, first, [
      ...installRepository,
      "--dry-run",
    ]);
    assert.equal(preview.data.outcome, "planned");
    await assert.rejects(readFile(join(path, ".memnive/config.json")));
    await assert.rejects(readFile(receiptPath(path)));
    const installed = (
      await installRuntime(path, first, [...installRepository, "--yes"])
    ).data;
    assert.equal(installed.workerRestarted, false);
    const firstId = installed.receipt.current.releaseId;
    await command(path, ["install", "--json"]);
    const slot = join(dirname(receiptPath(path)), "runtime-rust", firstId);
    const desktop = join(
      slot,
      process.platform === "win32" ? "memnive-desktop.exe" : "memnive-desktop",
    );
    const manifest = JSON.parse(
      await readFile(join(first, "memnive-binary-manifest.v2.json"), "utf8"),
    );
    assert.equal(
      sha(await readFile(desktop)),
      manifest.artifacts[0].desktop.sha256,
    );
    await run(
      join(slot, process.platform === "win32" ? "memnive.exe" : "memnive"),
      ["dashboard", "--home", path],
      { env: environment(path), timeout: 15_000 },
    );
    assert.equal(
      await readFile(join(path, "synthetic-desktop-started"), "utf8"),
      "started",
    );
    const worker = await command(path, ["worker", "start", "--yes", "--json"]);
    assert.ok(Number.isInteger(worker.data.processId));
    const config = await readFile(join(path, ".memnive/config.json"));
    const keyFiles = [
      "memnive/redaction/v1",
      "memnive/payload-fingerprint/v1",
    ].map((name) => join(path, ".memnive/keys", `${sha(name)}.key`));
    const keys = await Promise.all(keyFiles.map((file) => readFile(file)));
    const before = worker.data.processId;
    const updated = (await installRuntime(path, second, ["--yes"])).data;
    assert.equal(updated.workerRestarted, true);
    assert.notEqual(updated.receipt.current.releaseId, firstId);
    assert.equal(
      (await command(path, ["status", "--json"])).data.workerState,
      "ready",
    );
    const replacement = await command(path, [
      "worker",
      "start",
      "--yes",
      "--json",
    ]);
    assert.ok(Number.isInteger(replacement.data.processId));
    assert.notEqual(replacement.data.processId, before);
    assert.deepEqual(
      await readFile(join(path, ".memnive/config.json")),
      config,
    );
    assert.deepEqual(
      await Promise.all(keyFiles.map((file) => readFile(file))),
      keys,
    );
    const dataRoot = dirname(receiptPath(path));
    await writeFile(
      join(dataRoot, "runtime-update.v2.json"),
      JSON.stringify({
        schemaVersion: 2,
        before: installed.receipt,
        commandBefore: installed.receipt.current.command,
        after: updated.receipt,
        wasRunning: true,
      }),
    );
    assert.equal(
      (await command(path, ["status", "--json"])).data.runtime.recoveryRequired,
      true,
    );
    assert.equal(
      (await command(path, ["update", "--recover", "--yes", "--json"])).data
        .outcome,
      "recovered",
    );
    assert.equal(
      (await command(path, ["status", "--json"])).data.runtime.receipt.current
        .releaseId,
      firstId,
    );
    await installRuntime(path, second, ["--yes"]);
    const rolled = (
      await command(path, ["update", "--rollback", "--yes", "--json"])
    ).data;
    assert.equal(rolled.receipt.current.releaseId, firstId);
    const bad = await installRuntime(path, failedRelease, ["--yes"], 70);
    assert.equal(bad.outcome, "error");
    assert.equal(
      (await command(path, ["status", "--json"])).data.runtime.receipt.current
        .releaseId,
      firstId,
    );
    assert.equal(
      (await command(path, ["status", "--json"])).data.runtime.recoveryRequired,
      false,
    );
    assert.equal(
      (await command(path, ["update", "--recover", "--yes", "--json"])).data
        .outcome,
      "unchanged",
    );
    const uninstalled = await command(path, ["uninstall", "--yes"], {
      json: false,
    });
    assert.match(uninstalled, /^Memnive uninstalled\.$/mu);
    assert.deepEqual(
      await readFile(join(path, ".memnive/config.json")),
      config,
    );
    await assert.rejects(readFile(receiptPath(path)));
  },
);

test(
  "failed startup restores a Worker that started during runtime update",
  { skip: !enabled },
  async () => {
    const path = await home();
    const installed = (
      await installRuntime(path, first, [...installRepository, "--yes"])
    ).data;
    await command(path, ["install", "--json"]);
    assert.equal(
      (await command(path, ["status", "--json"])).data.workerState,
      "stopped",
    );
    const firstId = installed.receipt.current.releaseId;
    const data = dirname(receiptPath(path));
    const previous = join(
      data,
      "runtime-rust",
      firstId,
      process.platform === "win32" ? "memnive.exe" : "memnive",
    );
    // The staged release's probe starts the old Worker after the update's
    // initial Worker check. Save the journal when the new Worker fails.
    const failed = await command(
      path,
      ["__install-runtime", "--release", failedRelease, "--yes", "--json"],
      {
        status: 70,
        env: {
          MEMNIVE_TEST_PREVIOUS_WORKER: previous,
          MEMNIVE_TEST_UPDATE_JOURNAL: join(data, "runtime-update.v2.json"),
        },
      },
    );
    assert.match(failed.issues[0].message, /Updated Worker failed to start/u);
    const journal = JSON.parse(
      await readFile(join(path, "startup-journal.json"), "utf8"),
    );
    assert.equal(journal.wasRunning, false);
    const restored = (await command(path, ["status", "--json"])).data.runtime;
    assert.equal(restored.receipt.current.releaseId, firstId);
    assert.equal(restored.recoveryRequired, false);
    assert.equal(
      (await command(path, ["status", "--json"])).data.workerState,
      "ready",
    );
  },
);

test(
  "update refuses a different release after confirmation",
  { skip: !enabled || process.platform === "win32" },
  async () => {
    const path = await home();
    await installRuntime(path, first, [...installRepository, "--yes"]);
    await command(path, ["install", "--json"]);
    const receipt = await readFile(receiptPath(path));
    const status = () => command(path, ["status", "--json"]);
    assert.equal((await status()).data.workerState, "stopped");
    const source = join(path, "release");
    const replacement = join(path, "replacement");
    await symlink(second, source);
    await symlink(first, replacement);
    const { stdout } = await run("python3", [
      join(root, "scripts/rust-cli-wizard.py"),
      binary,
      path,
      join(path, "project"),
      JSON.stringify({
        args: ["__install-runtime", "--release", source],
        env: { PATH: tools },
        term: "dumb",
        answers: [
          [
            "activate this verified runtime",
            { keys: "y\n", replace: [replacement, source] },
          ],
        ],
      }),
    ]);
    const result = JSON.parse(stdout);
    assert.notEqual(result.status, 0);
    assert.ok(
      result.output.includes(
        "The release changed after confirmation. Run the command again to review the new release.",
      ),
      result.output,
    );
    assert.deepEqual(await readFile(receiptPath(path)), receipt);
    assert.equal((await status()).data.workerState, "stopped");
  },
);

test(
  "first install refuses a running Worker without an owned rollback command",
  { skip: !enabled },
  async () => {
    const unownedWorkerHome = await home();
    await command(unownedWorkerHome, ["install", "--json"]);
    await command(unownedWorkerHome, ["worker", "start", "--yes", "--json"]);
    await installRuntime(
      unownedWorkerHome,
      first,
      [...installRepository, "--yes"],
      78,
    );
    await assert.rejects(readFile(receiptPath(unownedWorkerHome)));
  },
);

test(
  "install repairs a damaged slot and excludes a broken runtime from rollback",
  { skip: !enabled },
  async () => {
    const path = await home();
    await installRuntime(path, first, [...installRepository, "--yes"]);
    const { receipt } = (await installRuntime(path, second, ["--yes"])).data;
    const slotDirectory = (slot) =>
      join(dirname(receiptPath(path)), "runtime-rust", slot.releaseId);
    const manifest = join(
      slotDirectory(receipt.previous),
      "memnive-binary-manifest.v2.json",
    );
    const bytes = await readFile(manifest);
    await writeFile(manifest, Buffer.concat([bytes, Buffer.from("\n")]));
    const rejected = await command(
      path,
      ["update", "--rollback", "--yes", "--json"],
      { status: 78 },
    );
    assert.equal(
      rejected.issues[0].message,
      "Installed release integrity failed.",
    );
    assert.match(rejected.data.recovery, /release installer/u);
    await writeFile(manifest, bytes);

    const desktop = join(
      slotDirectory(receipt.current),
      process.platform === "win32" ? "memnive-desktop.exe" : "memnive-desktop",
    );
    const executable = await readFile(desktop);
    await changeLastByte(desktop);
    const repaired = (await installRuntime(path, second, ["--yes"])).data;
    assert.equal(repaired.outcome, "applied");
    assert.deepEqual(repaired.receipt, receipt);
    assert.deepEqual(await readFile(desktop), executable);

    if (process.platform !== "win32") {
      const cli = join(slotDirectory(receipt.current), "memnive");
      await chmod(cli, 0o600);
      const restored = (await installRuntime(path, second, ["--yes"])).data;
      assert.equal(restored.outcome, "applied");
      assert.equal((await run(cli, ["--version"])).stdout.trim(), version);
    }
    await rm(slotDirectory(receipt.current), { recursive: true });
    await writeFile(slotDirectory(receipt.current), "damaged slot");
    const restored = (await installRuntime(path, second, ["--yes"])).data;
    assert.equal(restored.outcome, "applied");
    assert.deepEqual(await readFile(desktop), executable);

    await rm(slotDirectory(receipt.current), { recursive: true });
    const updated = (await installRuntime(path, first, ["--yes"])).data;
    assert.equal(updated.outcome, "applied");
    assert.equal(updated.receipt.previous, null);
  },
);

test(
  "invalid release payloads are rejected before command or data changes",
  { skip: !enabled },
  async (t) => {
    for (const [kind, message] of [
      ["binary", /Release executable checksum failed/u],
      ["desktop", /Desktop executable checksum failed/u],
      ["desktop-missing", /Desktop executable is missing/u],
      ["desktop-path", /Desktop release artifact failed validation/u],
      ["notices", /Release notices checksum failed/u],
      ["target", /This release does not support this platform/u],
      ["version", /Release executable version failed validation/u],
    ]) {
      await t.test(kind, async () => {
        const path = await home();
        const release = join(temporary, `tampered-${kind}`);
        await cp(first, release, { recursive: true });
        const manifestFile = join(release, "memnive-binary-manifest.v2.json");
        const manifest = JSON.parse(await readFile(manifestFile, "utf8"));
        const [artifact] = manifest.artifacts;
        switch (kind) {
          case "binary":
            await changeLastByte(join(release, artifact.path));
            break;
          case "desktop":
            await changeLastByte(join(release, artifact.desktop.path));
            break;
          case "desktop-missing":
            await rm(join(release, artifact.desktop.path));
            break;
          case "desktop-path":
            artifact.desktop.path = "../outside";
            await writeFile(manifestFile, JSON.stringify(manifest));
            break;
          case "notices":
            await changeLastByte(join(release, "third-party-notices.json"));
            break;
          case "target": {
            const other = target === "win32-x64" ? "linux-x64" : "win32-x64";
            const suffix = other === "win32-x64" ? ".exe" : "";
            artifact.target = other;
            artifact.path = `memnive-${version}-${other}${suffix}`;
            artifact.desktop.path = `memnive-desktop-${version}-${other}${suffix}`;
            await writeFile(manifestFile, JSON.stringify(manifest));
            break;
          }
          case "version": {
            manifest.version = `${version}-different`;
            manifest.gitTag = `v${manifest.version}`;
            for (const entry of [artifact, artifact.desktop]) {
              const original = entry.path;
              entry.path = original.replace(
                `-${version}-`,
                `-${manifest.version}-`,
              );
              await rename(join(release, original), join(release, entry.path));
            }
            await writeFile(manifestFile, JSON.stringify(manifest));
            break;
          }
        }
        const rejected = await installRuntime(
          path,
          release,
          [...installRepository, "--yes"],
          78,
        );
        assert.match(rejected.issues[0].message, message);
        await assert.rejects(readFile(join(path, ".memnive/config.json")), {
          code: "ENOENT",
        });
        await assert.rejects(readFile(receiptPath(path)), { code: "ENOENT" });
        await assert.rejects(readFile(shimPath(path)), { code: "ENOENT" });
      });
    }
  },
);

test(
  "standalone installer verifies SHA-256 checksums before execution without Node, Cargo or a compiler in PATH",
  { skip: !enabled },
  async () => {
    const path = await home();
    const windows = process.platform === "win32";
    const installer = join(temporary, windows ? "install.ps1" : "install.sh");
    await copyFile(
      join(first, windows ? "install.ps1" : "install.sh"),
      installer,
    );
    const { executable, env } = windows
      ? windowsPowerShell(environment(path))
      : { executable: "/bin/sh", env: environment(path) };
    const argumentsFor = (directory, dryRun = false) =>
      windows
        ? [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            installer,
            "-Version",
            `v${version}`,
            "-ReleaseDirectory",
            directory,
            "-HomeDirectory",
            path,
            dryRun ? "-DryRun" : "-Yes",
            "-Json",
          ]
        : [
            installer,
            "--version",
            `v${version}`,
            "--release-directory",
            directory,
            "--home",
            path,
            dryRun ? "--dry-run" : "--yes",
            "--json",
          ];
    const installerEnv = {
      ...env,
      XDG_DATA_HOME: join(temporary, "other-data"),
      XDG_BIN_HOME: join(temporary, "other-bin"),
      XDG_CACHE_HOME: join(temporary, "other-cache"),
      LOCALAPPDATA: join(temporary, "other-profile"),
    };
    const preview = await run(executable, argumentsFor(first, true), {
      env: installerEnv,
      timeout: 90_000,
    });
    assert.equal(JSON.parse(preview.stdout).data.outcome, "planned");
    const custom = join(path, "custom");
    const implicit = await run(
      executable,
      argumentsFor(first, true).filter(
        (arg) => ![path, "--home", "-HomeDirectory"].includes(arg),
      ),
      {
        env: {
          ...installerEnv,
          XDG_BIN_HOME: custom,
          XDG_DATA_HOME: custom,
          LOCALAPPDATA: custom,
        },
        timeout: 90_000,
      },
    );
    assert.equal(
      JSON.parse(implicit.stdout).data.command,
      windows
        ? join(custom, "Memnive/bin/memnive.cmd")
        : join(custom, "memnive"),
    );
    await assert.rejects(readFile(receiptPath(path)));
    const result = await run(executable, argumentsFor(first), {
      env: installerEnv,
      timeout: 90_000,
    });
    const installation = JSON.parse(result.stdout).data;
    assert.equal(installation.outcome, "applied");
    assert.equal(installation.receipt.repository, repository);
    assert.equal(result.stderr, "");
    const human = await run(
      executable,
      argumentsFor(first).filter((arg) => !["--json", "-Json"].includes(arg)),
      { env, timeout: 90_000 },
    );
    assert.match(human.stdout, /Memnive .*: unchanged/u);
    assert.match(human.stdout, /not on this terminal's PATH/u);
    assert.match(human.stdout, /Next: .* install --home/u);
    assert.match(human.stderr, /Verifying release checksums/u);
    const shim = shimPath(path);
    const invoked = windows
      ? await run(
          join(process.env.SystemRoot, "System32/cmd.exe"),
          ["/d", "/s", "/c", `""${shim}" --version"`],
          { env: environment(path), windowsVerbatimArguments: true },
        )
      : await run(shim, ["--version"], { env: environment(path) });
    assert.equal(invoked.stdout.trim(), version);
  },
);

test(
  "release packaging checks required inputs, native CPU headers and release tags",
  { skip: !enabled },
  async () => {
    const archive = `memnive-${version}-${target}.tar.gz`;
    const exe = process.platform === "win32" ? ".exe" : "";
    const members = execFileSync("tar", ["-tzf", archive], {
      cwd: first,
      encoding: "utf8",
    })
      .trim()
      .split(/\r?\n/u);
    assert.deepEqual(
      members.sort(),
      [
        `memnive-${version}-${target}${exe}`,
        `memnive-desktop-${version}-${target}${exe}`,
        "memnive-binary-manifest.v2.json",
        "third-party-notices.json",
      ].sort(),
    );
    const checksums = (await readFile(join(first, "SHA256SUMS"), "utf8"))
      .trim()
      .split("\n");
    for (const name of ["install.sh", "install.ps1"]) {
      const bytes = await readFile(join(first, name));
      assert.match(bytes.toString("utf8"), /synthetic\/memnive/u);
      assert.deepEqual(
        checksums.filter((line) => line.endsWith(`  ${name}`)),
        [`${sha(bytes)}  ${name}`],
      );
    }
    const notices = JSON.parse(
      await readFile(join(first, "third-party-notices.json"), "utf8"),
    );
    for (const name of [
      "npm:marked",
      "npm:react",
      "npm:react-dom",
      "npm:scheduler",
      "npm:zod",
      "tauri",
    ]) {
      assert.ok(
        notices.packages.some(
          (pkg) => pkg.name === name && pkg.notices.length > 0,
        ),
        `missing notices for ${name}`,
      );
    }
    const fake = Buffer.alloc(128);
    fake.writeUInt32LE(0xfeedfacf);
    fake.writeUInt32LE(0x01000007, 4);
    assert.throws(() => assertBinaryTarget(fake, "darwin-arm64"), /CPU/u);
    const cliOnly = join(temporary, "cli-only");
    await mkdir(cliOnly);
    await copyFile(binary, join(cliOnly, filename));
    assert.throws(
      () =>
        packageArchive({
          binary: join(cliOnly, filename),
          desktop: join(cliOnly, desktopFilename),
          output: join(temporary, "missing-desktop-release"),
          preview: true,
        }),
      /ENOENT/u,
    );
  },
);

test(
  "runtime accepts single-target and legacy four-target non-preview manifests",
  { skip: !enabled },
  async () => {
    const release = join(temporary, "manifest-compatibility");
    await cp(first, release, { recursive: true });
    const file = join(release, "memnive-binary-manifest.v2.json");
    const manifest = JSON.parse(await readFile(file, "utf8"));
    assert.equal(manifest.artifacts.length, 1);
    assert.equal(manifest.preview, true);
    manifest.preview = false;
    const [artifact] = manifest.artifacts;
    for (const platforms of [[target], targets]) {
      manifest.artifacts = platforms.map((platform) => {
        const suffix = `${version}-${platform}${platform === "win32-x64" ? ".exe" : ""}`;
        return {
          ...artifact,
          target: platform,
          path: `memnive-${suffix}`,
          desktop: { ...artifact.desktop, path: `memnive-desktop-${suffix}` },
        };
      });
      await writeFile(file, JSON.stringify(manifest));
      const result = await installRuntime(await home(), release, [
        ...installRepository,
        "--dry-run",
      ]);
      assert.equal(result.data.outcome, "planned");
    }
  },
);
