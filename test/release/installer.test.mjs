import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { existsSync } from "node:fs";
import {
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  truncate,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { promisify } from "node:util";
import test, { after, before } from "node:test";
import { windowsPowerShell } from "../../scripts/windows-powershell.mjs";

const root = resolve(import.meta.dirname, "../..");
const run = promisify(execFile);
const windows = process.platform === "win32";
let temporary, tools;
function powerShellBinaries(env, onWindows) {
  const binaries = new Map();
  const add = (name, executable) => {
    const key = onWindows ? resolve(executable).toLowerCase() : executable;
    if (!binaries.has(key)) binaries.set(key, { name, executable });
  };
  if (onWindows) {
    const preferred = windowsPowerShell(env).executable;
    const system = windowsPowerShell({ SystemRoot: env.SystemRoot }).executable;
    if (preferred !== system) add("PowerShell 7", preferred);
    if (existsSync(system)) add("Windows PowerShell 5.1", system);
  }
  if (env.MEMNIVE_POWERSHELL_TEST_BINARY)
    add("PowerShell override", env.MEMNIVE_POWERSHELL_TEST_BINARY);
  if (onWindows && !binaries.size) throw new Error("No PowerShell found");
  return [...binaries.values()];
}

function shellEnvironment(executable, env) {
  if (!/^powershell(?:\.exe)?$/iu.test(basename(executable))) return env;
  const clean = Object.fromEntries(
    Object.entries(env).filter(([key]) => key.toLowerCase() !== "psmodulepath"),
  );
  clean.PSModulePath = join(dirname(executable), "Modules");
  return clean;
}

const shells = powerShellBinaries(process.env, windows);
if (!shells.length) shells.push({ name: "PowerShell" });
const configurations = [
  {
    name: "Unix",
    enabled: !windows,
    executable: "/bin/sh",
    prefix: [],
    filename: "install.sh",
    home: "--home",
    version: "--version",
    help: "--help",
    local: "--release-directory",
    checkout: "--local",
    dryRun: "--dry-run",
    yes: "--yes",
    json: "--json",
  },
  ...shells.map(({ name, executable }) => ({
    name,
    enabled: Boolean(executable),
    executable,
    prefix: [
      "-NoProfile",
      "-NonInteractive",
      "-ExecutionPolicy",
      "Bypass",
      "-File",
    ],
    filename: "install.ps1",
    home: "-HomeDirectory",
    version: "-Version",
    help: "-Help",
    local: "-ReleaseDirectory",
    checkout: "-Local",
    dryRun: "-DryRun",
    yes: "-Yes",
    json: "-Json",
  })),
];
async function invoke(
  configuration,
  args,
  env = process.env,
  file = join(root, configuration.filename),
) {
  const { executable } = configuration;
  try {
    const result = await run(
      executable,
      [...configuration.prefix, file, ...args],
      { env: shellEnvironment(executable, env), timeout: 30_000 },
    );
    return { ...result, code: 0 };
  } catch (error) {
    if (typeof error.code !== "number") throw error;
    return error;
  }
}
before(async () => {
  temporary = await mkdtemp(join(windows ? tmpdir() : "/tmp", "mn-installer-"));
  for (const configuration of configurations.filter((c) => c.enabled)) {
    const source = (
      await readFile(join(root, configuration.filename), "utf8")
    ).replaceAll("@MEMNIVE_RELEASE_REPOSITORY@", "synthetic/memnive");
    await writeFile(join(temporary, configuration.filename), source);
  }
  if (windows) return;
  tools = await mkdtemp(join(temporary, "tools-"));
  for (const name of [
    "uname",
    "awk",
    "shasum",
    "tar",
    "gzip",
    "mktemp",
    "rm",
    "mkdir",
    "chmod",
    "cp",
  ]) {
    const executable = execFileSync("/usr/bin/which", [name], {
      encoding: "utf8",
    }).trim();
    await symlink(executable, join(tools, name));
  }
});
after(async () => {
  if (temporary) await rm(temporary, { recursive: true, force: true });
});

test("PowerShell resolution uses absolute paths and isolates 5.1 modules", async () => {
  const programFiles = join(temporary, "Program Files");
  const pwsh = join(programFiles, "PowerShell/7/pwsh.exe");
  const env = {
    PROGRAMFILES: programFiles,
    SystemRoot: join(temporary, "Windows"),
    PATH: "isolated",
    PSModulePath: "from pwsh",
    psMODULEpath: "also from pwsh",
  };
  const fallback = join(
    env.SystemRoot,
    "System32/WindowsPowerShell/v1.0/powershell.exe",
  );
  const shell = windowsPowerShell(env);
  assert.equal(shell.executable, fallback);
  assert.deepEqual(shell.env, {
    PROGRAMFILES: programFiles,
    SystemRoot: env.SystemRoot,
    PATH: "isolated",
    PSModulePath: join(dirname(fallback), "Modules"),
  });
  assert.equal(env.PSModulePath, "from pwsh");
  assert.throws(
    () => windowsPowerShell({ SystemRoot: "relative" }),
    /SystemRoot/u,
  );
  await mkdir(pwsh, { recursive: true });
  assert.equal(windowsPowerShell(env).executable, fallback);
  await rm(pwsh, { recursive: true });
  await writeFile(pwsh, "");
  assert.deepEqual(windowsPowerShell(env), { executable: pwsh, env });
  assert.equal(
    windowsPowerShell({ ...env, PROGRAMFILES: "relative" }).executable,
    fallback,
  );
});

for (const configuration of configurations) {
  test(
    `${configuration.name} help and version validation precede repository checks`,
    { skip: !configuration.enabled },
    async () => {
      // Windows PowerShell 5.1 crashes at CLR startup when USERPROFILE is set
      // to an empty string, whereas omitting HOME/USERPROFILE tests unset homes
      // cleanly across Unix, PowerShell 7, and Windows PowerShell 5.1.
      const env = Object.fromEntries(
        Object.entries(process.env).filter(
          ([key]) => !/^(?:home|userprofile)$/iu.test(key),
        ),
      );
      const help = await invoke(configuration, [configuration.help], env);
      assert.equal(help.code, 0, help.stderr);
      assert.match(help.stdout, /latest stable release/u);
      assert.match(help.stdout, /builds this checkout/u);
      for (const version of ["", "nonsense", "1.2", "1.2.3\ninvalid"]) {
        const invalid = await invoke(
          configuration,
          [configuration.home, temporary, configuration.version, version],
          env,
        );
        assert.equal(invalid.code, 64, `${version}: ${invalid.stderr}`);
      }
      for (const version of ["0.1.0", "v0.1.0"]) {
        const valid = await invoke(
          configuration,
          [configuration.home, temporary, configuration.version, version],
          env,
        );
        assert.equal(valid.code, 78, valid.stderr);
        assert.match(valid.stderr, /configured repository/u);
      }
      const local = await invoke(
        configuration,
        [configuration.home, temporary, configuration.local, temporary],
        env,
      );
      assert.equal(local.code, 64, local.stderr);
      assert.match(local.stderr, /version is required/iu);
    },
  );
}

for (const configuration of configurations) {
  test(
    `${configuration.name} local checkout passes its options to the build and keeps dry-run read-only`,
    { skip: !configuration.enabled },
    async () => {
      const source = join(temporary, `${configuration.name} checkout`);
      const home = join(source, "isolated home");
      const log = join(source, "arguments.json");
      await mkdir(join(source, "crates/memnive"), { recursive: true });
      await mkdir(join(source, "scripts"));
      await writeFile(join(source, "package.json"), "{}");
      await writeFile(join(source, "crates/memnive/Cargo.toml"), "");
      await writeFile(
        join(source, "scripts/install-local.mjs"),
        'import { writeFileSync } from "node:fs";\nwriteFileSync(process.env.MEMNIVE_TEST_LOG, JSON.stringify(process.argv.slice(2)));\nconsole.log("installer output");\nprocess.exitCode = Number(process.env.MEMNIVE_TEST_STATUS);\n',
      );
      const file = join(source, configuration.filename);
      await writeFile(file, await readFile(join(root, configuration.filename)));
      const local = (args, status = 0) =>
        invoke(
          configuration,
          [configuration.checkout, ...args],
          {
            ...process.env,
            MEMNIVE_TEST_LOG: log,
            MEMNIVE_TEST_STATUS: String(status),
          },
          file,
        );
      const options = [configuration.home, home, configuration.json];
      const dryRun = await local([...options, configuration.dryRun]);
      assert.equal(dryRun.code, 0, dryRun.stderr);
      assert.equal(JSON.parse(dryRun.stdout).data.outcome, "planned");
      for (const option of [configuration.version, configuration.local]) {
        const invalid = await local([...options, option, "0.1.0"]);
        assert.equal(invalid.code, 64, invalid.stderr);
        assert.match(invalid.stderr, /cannot be combined/u);
      }
      await assert.rejects(readFile(log), { code: "ENOENT" });
      for (const [args, passed, status] of [
        [[], [], 0],
        [
          [...options, configuration.yes],
          [configuration.home, home, configuration.yes, configuration.json],
          23,
        ],
      ]) {
        const result = await local(args, status);
        assert.equal(result.code, status, result.stderr);
        assert.equal(result.stdout.trim(), "installer output");
        assert.deepEqual(JSON.parse(await readFile(log, "utf8")), passed);
      }
      await rm(log);
      await rm(join(source, "crates/memnive/Cargo.toml"));
      const invalidSource = await local(options);
      assert.equal(invalidSource.code, 64, invalidSource.stderr);
      assert.match(invalidSource.stderr, /from a Memnive checkout/u);
      await assert.rejects(readFile(log), { code: "ENOENT" });
    },
  );
}

for (const { name, executable } of shells) {
  test(
    `${name} HTTP installer verifies redirects and keeps iex in the caller session`,
    { skip: !windows },
    async () => {
      const work = await mkdtemp(join(temporary, "http-powershell-"));
      const binaryName = "memnive-0.1.0-win32-x64.exe";
      const binary = join(work, binaryName);
      const log = join(work, "runtime.log");
      const runtimePath = join(work, "runtime-path.log");
      const rust = join(work, "runtime.rs");
      await writeFile(
        rust,
        'fn main(){let args=std::env::args().skip(1).collect::<Vec<_>>().join(" ");std::fs::write(std::env::var("MEMNIVE_TEST_LOG").unwrap(),args).unwrap();std::fs::write(std::env::var("MEMNIVE_TEST_PATH_LOG").unwrap(),std::env::var("PATH").unwrap()).unwrap();std::process::exit(std::env::var("MEMNIVE_TEST_STATUS").unwrap_or_else(|_|"0".into()).parse().unwrap());}\n',
      );
      execFileSync("rustc", ["--edition=2024", rust, "-o", binary]);
      const archive = join(work, `${binaryName.replace(/\.exe$/u, "")}.tar.gz`);
      execFileSync(join(process.env.SystemRoot, "System32", "tar.exe"), [
        "-czf",
        archive,
        "-C",
        work,
        binaryName,
      ]);
      const bytes = await readFile(archive);
      const checksum = createHash("sha256").update(bytes).digest("hex");
      let base = "";
      let mode = "ok";
      const server = createServer((request, response) => {
        if (request.url === "/synthetic/memnive/releases/latest") {
          response
            .writeHead(
              mode === "lookup-404" ? 404 : 302,
              mode === "invalid-redirect"
                ? { location: "https://example.com/" }
                : { location: `${base}/synthetic/memnive/releases/tag/v0.1.0` },
            )
            .end();
        } else if (
          request.url ===
          "/synthetic/memnive/releases/download/v0.1.0/SHA256SUMS"
        ) {
          response
            .writeHead(mode === "asset-404" ? 404 : 200)
            .end(
              `${mode === "bad-checksum" ? "0".repeat(64) : checksum}  ${basename(archive)}\n`,
            );
        } else if (
          request.url ===
          `/synthetic/memnive/releases/download/v0.1.0/${basename(archive)}`
        ) {
          response
            .writeHead(302, { location: `/asset/${basename(archive)}` })
            .end();
        } else if (request.url === `/asset/${basename(archive)}`) {
          response.writeHead(mode === "asset-404" ? 404 : 200).end(bytes);
        } else response.writeHead(404).end();
      });
      await new Promise((resolveListen) =>
        server.listen(0, "127.0.0.1", resolveListen),
      );
      base = `http://127.0.0.1:${server.address().port}`;
      const file = join(work, "install.ps1");
      const source = (await readFile(join(root, "install.ps1"), "utf8"))
        .replaceAll("https://github.com", base)
        .replaceAll("@MEMNIVE_RELEASE_REPOSITORY@", "synthetic/memnive")
        .replace("$Uri.Scheme -cne 'https'", "$Uri.Scheme -cne 'http'")
        .replace("$Next.Scheme -cne 'https'", "$Next.Scheme -cne 'http'")
        .replace(
          "$Target.Scheme -cne 'https' -or $Target.Host -cne 'github.com'",
          "$Target.Scheme -cne 'http' -or $Target.Host -cne '127.0.0.1'",
        );
      await writeFile(file, source);
      const appData = join(work, "local app data");
      const beforePath = "C:\\memnive-test-path";
      const env = {
        ...process.env,
        LOCALAPPDATA: appData,
        PATH: beforePath,
        MEMNIVE_TEST_LOG: log,
        MEMNIVE_TEST_PATH_LOG: runtimePath,
        MEMNIVE_INSTALLER: file,
        MEMNIVE_TEST_STATUS: "0",
      };
      try {
        const installed = await invoke(
          configurations.find((item) => item.executable === executable),
          ["-Version", "v0.1.0", "-Yes"],
          env,
          file,
        );
        assert.equal(installed.code, 0, installed.stderr);
        assert.match(await readFile(log, "utf8"), /--yes/u);

        const customHome = join(work, "custom home");
        const installedCustomHome = await invoke(
          configurations.find((item) => item.executable === executable),
          ["-Version", "v0.1.0", "-Yes", "-HomeDirectory", customHome],
          env,
          file,
        );
        assert.equal(installedCustomHome.code, 0, installedCustomHome.stderr);
        const customHomeLog = await readFile(log, "utf8");
        assert.match(customHomeLog, /--home/u);
        assert.ok(customHomeLog.includes(customHome), customHomeLog);

        for (const failure of [
          "lookup-404",
          "invalid-redirect",
          "asset-404",
          "bad-checksum",
        ]) {
          mode = failure;
          const result = await invoke(
            configurations.find((item) => item.executable === executable),
            failure === "lookup-404" || failure === "invalid-redirect"
              ? []
              : ["-Version", "v0.1.0", "-Yes"],
            { ...shellEnvironment(executable, env), MEMNIVE_TEST_STATUS: "0" },
            file,
          );
          assert.notEqual(result.code, 0, `${failure}: ${result.stderr}`);
        }
        mode = "ok";

        const command =
          "$beforePath = $env:Path; Get-Content -LiteralPath $env:MEMNIVE_INSTALLER -Raw | iex; [Console]::WriteLine('AFTER'); [Console]::WriteLine('BEFORE_PATH=' + $beforePath); [Console]::WriteLine('AFTER_PATH=' + $env:Path)";
        const iex = await run(
          executable,
          [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            command,
          ],
          { env: shellEnvironment(executable, env), timeout: 30_000 },
        );
        assert.match(iex.stdout, /AFTER\r?\n/u);
        assert.match(
          iex.stdout,
          new RegExp(
            `AFTER_PATH=${join(appData, "Memnive", "bin").replaceAll("\\", "\\\\")};`,
            "u",
          ),
        );
        assert.ok(
          (await readFile(runtimePath, "utf8")).startsWith(
            `${join(appData, "Memnive", "bin")};`,
          ),
        );
        assert.match(await readFile(log, "utf8"), /--yes/u);

        env.MEMNIVE_TEST_STATUS = "23";
        const failedBare = await run(
          executable,
          [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "Get-Content -LiteralPath $env:MEMNIVE_INSTALLER -Raw | iex",
          ],
          { env: shellEnvironment(executable, env), timeout: 30_000 },
        ).catch((error) => error);
        assert.ok(
          typeof failedBare.code === "number" && failedBare.code !== 0,
          `expected non-zero numeric exit code, got ${failedBare.code}: ${failedBare.stdout}${failedBare.stderr}`,
        );

        const safeCommand =
          "[Console]::WriteLine('BEFORE_PATH=' + $env:Path); try { Get-Content -LiteralPath $env:MEMNIVE_INSTALLER -Raw | iex } catch { [Console]::WriteLine('CAUGHT') }; [Console]::WriteLine('AFTER'); [Console]::WriteLine('AFTER_PATH=' + $env:Path)";
        const failedIex = await run(
          executable,
          [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            safeCommand,
          ],
          { env: shellEnvironment(executable, env), timeout: 30_000 },
        );
        assert.match(failedIex.stdout, /CAUGHT\r?\n/u);
        assert.match(failedIex.stdout, /AFTER\r?\n/u);
        const before = failedIex.stdout.match(/BEFORE_PATH=(.*)\r?\n/u)?.[1];
        const after = failedIex.stdout.match(/AFTER_PATH=(.*)\r?\n/u)?.[1];
        assert.ok(before, failedIex.stdout);
        assert.equal(after, before);

        const caller = join(work, "caller.ps1");
        await writeFile(caller, `${command}\n`);
        env.MEMNIVE_TEST_STATUS = "0";
        const fromScript = await run(
          executable,
          [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            caller,
          ],
          { env: shellEnvironment(executable, env), timeout: 30_000 },
        );
        assert.match(fromScript.stdout, /AFTER\r?\n/u);
        assert.match(await readFile(log, "utf8"), /--yes/u);
      } finally {
        await new Promise((resolveClose) => server.close(resolveClose));
      }
    },
  );

  test(
    `${name} local install puts the command first on the caller's PATH only after success`,
    { skip: !windows },
    async () => {
      const source = join(temporary, `${name} session`);
      await mkdir(join(source, "crates/memnive"), { recursive: true });
      await mkdir(join(source, "scripts"));
      await writeFile(join(source, "package.json"), "{}");
      await writeFile(join(source, "crates/memnive/Cargo.toml"), "");
      await writeFile(
        join(source, "scripts/install-local.mjs"),
        "process.exitCode = Number(process.env.MEMNIVE_TEST_STATUS);\n",
      );
      const file = join(source, "install.ps1");
      await writeFile(file, await readFile(join(root, "install.ps1")));
      const appData = join(source, "local app data");
      const bin = join(appData, "Memnive", "bin");
      const other = join(source, "older memnive");
      // The caller's own session runs the installer and reports its PATH after.
      const script = [
        "$env:Path = $env:MEMNIVE_TEST_PATH",
        "if ($env:MEMNIVE_TEST_HOME) { & $env:MEMNIVE_TEST_INSTALLER -Local -Yes -HomeDirectory $env:MEMNIVE_TEST_HOME }",
        "else { & $env:MEMNIVE_TEST_INSTALLER -Local -Yes }",
        "[Console]::Out.WriteLine('PATH=' + $env:Path)",
      ].join("\n");
      const before = [other, bin, process.env.PATH].join(";");
      const session = async (status, home = "") => {
        const env = shellEnvironment(executable, process.env);
        const { stdout } = await run(
          executable,
          [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
          ],
          {
            env: {
              ...env,
              LOCALAPPDATA: appData,
              MEMNIVE_TEST_PATH: before,
              MEMNIVE_TEST_INSTALLER: file,
              MEMNIVE_TEST_HOME: home,
              MEMNIVE_TEST_STATUS: String(status),
            },
            timeout: 30_000,
          },
        ).catch((error) => error);
        return stdout.trim().split(/\r?\n/u).at(-1);
      };
      assert.equal(
        await session(0),
        `PATH=${[bin, other, process.env.PATH].join(";")}`,
      );
      assert.equal(await session(23), `PATH=${before}`);
      assert.equal(await session(0, join(source, "home")), `PATH=${before}`);
    },
  );
}

test(
  "local builds go through the release installer and stop at the first failure",
  { skip: windows },
  async () => {
    const source = join(temporary, "local build");
    const bin = join(source, "bin");
    const log = join(source, "commands.log");
    await mkdir(join(source, "scripts"), { recursive: true });
    await mkdir(bin);
    for (const file of [
      "install-local.mjs",
      "native-build.mjs",
      "windows-powershell.mjs",
    ])
      await writeFile(
        join(source, "scripts", file),
        await readFile(join(root, "scripts", file)),
      );
    await writeFile(
      join(source, "scripts/package-release.mjs"),
      `import { copyFileSync, writeFileSync } from "node:fs";
export const packageArchive = ({ output }) =>
  writeFileSync(output + "/archive", "");
export const writeInstallers = ({ output }) =>
  copyFileSync("release-installer.sh", output + "/install.sh");
`,
    );
    await writeFile(
      join(source, "release-installer.sh"),
      `test -f "$4/archive"
echo "install $*" >> "$MEMNIVE_TEST_LOG"
echo installed
exit "$MEMNIVE_TEST_STATUS"
`,
    );
    for (const name of ["pnpm", "cargo"])
      await writeFile(
        join(bin, name),
        `#!/bin/sh
echo "${name} $*" >> "$MEMNIVE_TEST_LOG"
[ "$MEMNIVE_TEST_FAIL" != "${name} $*" ] || exit 23
if [ "${name}" = cargo ]; then
  printf '#!/bin/sh\necho 1.2.3\n' > built
  chmod 700 built
  printf '{"executable":null}\n{"executable":"%s/built"}\n{"reason":"build-finished"}\n' "$PWD"
else
  echo "pnpm output"
fi
`,
        { mode: 0o700 },
      );
    const commands = [
      "pnpm install --frozen-lockfile",
      "pnpm run build:desktop",
      "cargo build --locked --release --message-format=json-render-diagnostics -p memnive --features cli,dashboard-http,mcp-http --bin memnive",
      "cargo build --locked --release --message-format=json-render-diagnostics -p memnive-desktop",
    ];
    const checkout = await realpath(source);
    const assets = join(checkout, "target/local-assets");
    const build = async (fail = "", status = 0) => {
      await writeFile(log, "");
      const result = await run(
        process.execPath,
        [join(source, "scripts/install-local.mjs"), "--yes"],
        {
          env: {
            ...process.env,
            PATH: `${bin}:${process.env.PATH}`,
            MEMNIVE_TEST_LOG: log,
            MEMNIVE_TEST_FAIL: fail,
            MEMNIVE_TEST_STATUS: String(status),
          },
        },
      ).catch((error) => error);
      await assert.rejects(realpath(assets), { code: "ENOENT" });
      return {
        code: result.code ?? 0,
        stdout: result.stdout,
        log: (await readFile(log, "utf8")).trim().split("\n"),
      };
    };
    const installed = [
      ...commands,
      `install --version 1.2.3 --release-directory ${assets} --local-checkout ${checkout} --yes`,
    ];
    assert.deepEqual(await build(), {
      code: 0,
      stdout: "installed\n",
      log: installed,
    });
    assert.deepEqual(await build("", 75), {
      code: 75,
      stdout: "installed\n",
      log: installed,
    });
    assert.deepEqual(await build(commands[1]), {
      code: 23,
      stdout: "",
      log: commands.slice(0, 2),
    });
  },
);

test(
  "Unix checks local assets before and after copying",
  { skip: windows },
  async () => {
    const work = await mkdtemp(join(temporary, "local-assets-"));
    const sums = join(work, "SHA256SUMS");
    const install = () =>
      invoke(
        configurations[0],
        ["--version", "0.1.0", "--release-directory", work],
        { ...process.env, PATH: work + ":" + process.env.PATH },
        join(temporary, "install.sh"),
      );
    assert.match((await install()).stderr, /could not find release asset/u);
    const source = join(work, "original");
    await writeFile(source, "");
    await symlink(source, sums);
    assert.match((await install()).stderr, /must be a regular file/u);
    await rm(sums);
    await writeFile(sums, "");
    await writeFile(
      join(work, "cp"),
      '#!/bin/sh\ndd if=/dev/zero of="$2" bs=1 count=1 seek=268435456\n',
      { mode: 0o700 },
    );
    assert.match((await install()).stderr, /exceeds the size limit/u);
  },
);

test(
  "Unix rejects oversized local archives before checksum verification",
  { skip: windows },
  async () => {
    const work = await mkdtemp(join(temporary, "local-size-"));
    const archive = join(
      work,
      `memnive-0.1.0-${process.platform}-${process.arch}.tar.gz`,
    );
    await writeFile(join(work, "SHA256SUMS"), "");
    await writeFile(archive, "");
    await truncate(archive, 256 * 1024 * 1024 + 1);
    const result = await invoke(
      configurations[0],
      ["--version", "0.1.0", "--release-directory", work],
      process.env,
      join(temporary, "install.sh"),
    );
    assert.notEqual(result.code, 0);
    assert.match(result.stderr, /release asset exceeds the size limit/u);
  },
);

test(
  "Unix HTTP installer follows lowercase redirects, verifies assets, and supports pinned versions",
  { skip: windows },
  async () => {
    const work = await mkdtemp(join(temporary, "http-install-"));
    const asset = `memnive-0.1.0-${process.platform}-${process.arch === "arm64" ? "arm64" : "x64"}.tar.gz`;
    const runtime = join(work, asset.replace(/\.tar\.gz$/u, ""));
    const log = join(work, "runtime.log");
    await writeFile(
      runtime,
      `#!/bin/sh\nprintf '%s\\n' "$*" > "$MEMNIVE_TEST_LOG"\n`,
      { mode: 0o700 },
    );
    const archive = join(work, asset);
    execFileSync("tar", ["-czf", archive, "-C", work, basename(runtime)]);
    const bytes = await readFile(archive);
    const checksum = createHash("sha256").update(bytes).digest("hex");
    let base = "";
    let mode = "redirect";
    let latestRequests = 0;
    const server = createServer((request, response) => {
      if (request.url === "/synthetic/memnive/releases/latest") {
        latestRequests += 1;
        if (mode === "lookup-404") {
          response.writeHead(404).end();
        } else {
          response
            .writeHead(302, {
              location:
                mode === "invalid-tag"
                  ? "https://example.com/"
                  : `${base}/synthetic/memnive/releases/tag/v0.1.0`,
            })
            .end();
        }
      } else if (
        request.url === "/synthetic/memnive/releases/download/v0.1.0/SHA256SUMS"
      ) {
        response
          .writeHead(mode === "asset-404" ? 404 : 200)
          .end(`${mode === "bad-sum" ? "0".repeat(64) : checksum}  ${asset}\n`);
      } else if (
        request.url === `/synthetic/memnive/releases/download/v0.1.0/${asset}`
      ) {
        response.writeHead(302, { location: `/asset/${asset}` }).end();
      } else if (request.url === `/asset/${asset}`) {
        response.writeHead(mode === "asset-404" ? 404 : 200).end(bytes);
      } else response.writeHead(404).end();
    });
    await new Promise((resolveListen) =>
      server.listen(0, "127.0.0.1", resolveListen),
    );
    const { port } = server.address();
    base = `http://127.0.0.1:${port}`;
    const httpInstaller = join(work, "install.sh");
    const renamedInstaller = join(work, "memnive-setup");
    const source = (await readFile(join(root, "install.sh"), "utf8"))
      .replaceAll("https://github.com", `http://127.0.0.1:${port}`)
      .replaceAll("@MEMNIVE_RELEASE_REPOSITORY@", "synthetic/memnive")
      .replaceAll("--proto '=https' --proto-redir '=https'", "")
      .replaceAll("--proto '=https'", "");
    await writeFile(httpInstaller, source);
    await writeFile(renamedInstaller, source);
    const runHttp = (args = []) =>
      invoke(
        configurations[0],
        ["--home", work, ...args],
        {
          ...process.env,
          HOME: work,
          TMPDIR: work,
          PATH: `${tools}:${process.env.PATH}`,
          MEMNIVE_TEST_LOG: log,
        },
        httpInstaller,
      );
    try {
      const installed = await runHttp();
      assert.equal(installed.code, 0, installed.stderr);
      const fileArguments = await readFile(log, "utf8");
      assert.match(fileArguments, /__install-runtime/u);
      assert.doesNotMatch(fileArguments, /--yes/u);
      await rm(log);
      const renamed = await invoke(
        configurations[0],
        ["--home", work],
        {
          ...process.env,
          HOME: work,
          TMPDIR: work,
          PATH: `${tools}:${process.env.PATH}`,
          MEMNIVE_TEST_LOG: log,
        },
        renamedInstaller,
      );
      assert.equal(renamed.code, 0, renamed.stderr);
      assert.doesNotMatch(await readFile(log, "utf8"), /--yes/u);
      const piped = await new Promise((resolveRun, rejectRun) => {
        const child = spawn("/bin/sh", ["-s", "--", "--home", work], {
          env: {
            ...process.env,
            HOME: work,
            TMPDIR: work,
            PATH: `${tools}:${process.env.PATH}`,
            MEMNIVE_TEST_LOG: log,
          },
        });
        let stdout = "";
        let stderr = "";
        child.stdout.setEncoding("utf8").on("data", (chunk) => {
          stdout += chunk;
        });
        child.stderr.setEncoding("utf8").on("data", (chunk) => {
          stderr += chunk;
        });
        child.on("error", rejectRun);
        child.on("close", (code) => resolveRun({ code, stdout, stderr }));
        child.stdin.end(source);
      });
      assert.equal(piped.code, 0, piped.stderr);
      assert.match(await readFile(log, "utf8"), /--yes/u);
      assert.equal(mode, "redirect");
      await rm(log);
      const requestsBeforePinned = latestRequests;
      const pinned = await runHttp(["--version", "v0.1.0"]);
      assert.equal(pinned.code, 0, pinned.stderr);
      assert.equal(latestRequests, requestsBeforePinned);
      for (const failure of [
        "lookup-404",
        "invalid-tag",
        "asset-404",
        "bad-sum",
      ]) {
        mode = failure;
        const result = await runHttp();
        assert.notEqual(result.code, 0, failure);
      }
    } finally {
      await new Promise((resolveClose) => server.close(resolveClose));
    }
  },
);

for (const config of configurations) {
  test(
    `${config.name} reports missing remote download tools`,
    {
      skip: !config.enabled || config.filename !== "install.sh",
    },
    async () => {
      const home = await mkdtemp(join(temporary, "release-"));
      const result = await invoke(
        config,
        [config.home, home, config.json, config.version, "v0.1.0"],
        { ...process.env, PATH: tools, TMPDIR: temporary },
        join(temporary, config.filename),
      );
      assert.equal(result.code, 70, result.stderr);
      assert.match(result.stderr, /curl is required/u);
      assert.match(result.stdout, /^$/u);
    },
  );
}
