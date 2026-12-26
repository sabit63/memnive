import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import {
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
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
const expectedChecksum = createHash("sha256")
  .update("expected binary")
  .digest("hex");
let temporary, installer, tools;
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
  installer = join(temporary, "install.sh");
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
  await mkdir(dirname(fallback), { recursive: true });
  await writeFile(fallback, "");
  const override = join(temporary, "custom.exe");
  assert.deepEqual(
    powerShellBinaries(
      { ...env, MEMNIVE_POWERSHELL_TEST_BINARY: override },
      true,
    ).map(({ executable }) => executable),
    [pwsh, fallback, override],
  );
  assert.deepEqual(shellEnvironment(fallback, env), shell.env);
  assert.equal(shellEnvironment(pwsh, env), env);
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
    for (const [index, command] of commands.entries())
      assert.deepEqual(await build(command), {
        code: 23,
        stdout: "",
        log: commands.slice(0, index + 1),
      });
  },
);

test(
  "Unix installer rejects a missing release asset",
  { skip: windows },
  async () => {
    const directory = await mkdtemp(join(temporary, "missing-asset-"));
    const asset = `memnive-0.1.0-${process.platform}-${process.arch}.tar.gz`;
    await writeFile(
      join(directory, "SHA256SUMS"),
      `${expectedChecksum}  ${asset}\n`,
    );
    const result = await invoke(
      configurations[0],
      [
        "--home",
        directory,
        "--version",
        "0.1.0",
        "--release-directory",
        directory,
        "--json",
      ],
      { ...process.env, PATH: tools },
      installer,
    );
    assert.equal(result.code, 70, result.stderr);
    assert.equal(result.stdout, "");
    assert.ok(
      result.stderr.includes(`could not copy release asset: ${asset}`),
      result.stderr,
    );
  },
);

async function writeGhStub(bin) {
  if (!windows) {
    await writeFile(
      join(bin, "gh"),
      `#!/bin/sh
(printf '%s' "$1"; shift; printf '\\t%s' "$@"; printf '\\n') >> "$MEMNIVE_TEST_LOG"
[ "$GH_PROMPT_DISABLED:$GH_NO_UPDATE_NOTIFIER" = '1:1' ] || exit 91
if read -r line; then exit 92; fi
if [ "$2" = "$MEMNIVE_TEST_FAIL" ]; then echo 'release not found' >&2; exit 1; fi
case "$2" in
  view) printf '%s\\n' "$MEMNIVE_TEST_TAG" ;;
  download) cp "$MEMNIVE_TEST_ASSETS/$7" "$9" ;;
  *) exit 93 ;;
esac
`,
      { mode: 0o700 },
    );
    return;
  }
  const source = join(dirname(bin), "gh-stub.cs");
  await writeFile(
    source,
    `using System;
using System.IO;
public static class GhStub {
  public static int Main(string[] args) {
    if (args[0] == "__install-runtime") { Console.WriteLine("runtime invoked"); return 0; }
    File.AppendAllText(Environment.GetEnvironmentVariable("MEMNIVE_TEST_LOG"), String.Join("\\t", args) + Environment.NewLine);
    if (Environment.GetEnvironmentVariable("GH_PROMPT_DISABLED") != "1" ||
        Environment.GetEnvironmentVariable("GH_NO_UPDATE_NOTIFIER") != "1") return 91;
    if (Console.In.Read() != -1) return 92;
    if (args[1] == Environment.GetEnvironmentVariable("MEMNIVE_TEST_FAIL")) {
      Console.Error.WriteLine("release not found");
      return 1;
    }
    if (args[1] == "view") Console.WriteLine(Environment.GetEnvironmentVariable("MEMNIVE_TEST_TAG"));
    else if (args[1] == "download") File.Copy(Path.Combine(Environment.GetEnvironmentVariable("MEMNIVE_TEST_ASSETS"), args[6]), args[8]);
    else return 93;
    return 0;
  }
}`,
  );
  // PowerShell 7.1+ no longer supports Add-Type -OutputType ConsoleApplication.
  await run(
    join(
      process.env.SystemRoot,
      "Microsoft.NET/Framework64/v4.0.30319/csc.exe",
    ),
    ["/nologo", "/target:exe", `/out:${join(bin, "gh.exe")}`, source],
  );
}

for (const config of configurations) {
  test(
    `${config.name} installs verified gh release assets and reports lookup, download and integrity failures`,
    {
      skip: !config.enabled || (config.filename === "install.ps1" && !windows),
    },
    async () => {
      const home = await mkdtemp(join(temporary, "release-"));
      const bin = windows ? join(home, "tools") : tools;
      if (windows) await mkdir(bin);
      const log = join(home, "gh.log");
      const assets = join(home, "release assets");
      await mkdir(assets);
      const env = {
        ...process.env,
        PATH: bin,
        TMPDIR: temporary,
        PROCESSOR_ARCHITECTURE: "AMD64",
        GH_HOST: "other.example",
        GH_PROMPT_DISABLED: "0",
        GH_NO_UPDATE_NOTIFIER: "0",
        MEMNIVE_TEST_TAG: "v0.1.0",
        MEMNIVE_TEST_LOG: log,
        MEMNIVE_TEST_ASSETS: assets,
      };
      const pinned = [config.version, "v0.1.0"];
      const runInstaller = async (args = [], override = {}) => {
        await writeFile(log, "");
        return invoke(
          config,
          [config.home, home, config.json, ...args],
          { ...env, ...override },
          join(temporary, config.filename),
        );
      };
      const records = async () =>
        (await readFile(log, "utf8"))
          .split(/\r?\n/u)
          .filter(Boolean)
          .map((line) => line.split("\t"));
      const missing = await runInstaller(pinned);
      assert.equal(missing.code, 70, missing.stderr);
      assert.match(missing.stderr, /gh is required.*gh auth login/iu);
      assert.ok(missing.stderr.includes(config.local));
      assert.ok(missing.stderr.includes(config.version));
      await writeGhStub(bin);

      const repo = "github.com/synthetic/memnive";
      const view = [
        "release",
        "view",
        "--repo",
        repo,
        "--json",
        "tagName",
        "--jq",
        ".tagName",
      ];
      const target = windows
        ? "win32-x64.exe"
        : `${process.platform}-${process.arch}`;
      const binary = `memnive-0.1.0-${target}`;
      const files = [
        binary,
        `memnive-desktop-0.1.0-${target}`,
        "memnive-binary-manifest.v2.json",
        "third-party-notices.json",
      ];
      const contents = windows
        ? await readFile(join(bin, "gh.exe"))
        : "#!/bin/sh\necho 'runtime invoked'\n";
      const archive = `memnive-0.1.0-${process.platform}-${process.arch}.tar.gz`;
      for (const file of files)
        await writeFile(join(assets, file), file === binary ? contents : file);
      execFileSync("tar", ["-czf", archive, ...files], {
        cwd: assets,
        env: { ...process.env, COPYFILE_DISABLE: "1" },
      });
      for (const file of files) await rm(join(assets, file));
      const checksum = async () => {
        const data = await readFile(join(assets, archive));
        await writeFile(
          join(assets, "SHA256SUMS"),
          `${createHash("sha256").update(data).digest("hex")}  ${archive}\n`,
        );
      };
      await checksum();

      const assertDownloads = (calls, names) => {
        assert.equal(calls.length, names.length);
        const stage = dirname(calls[0].at(-1));
        assert.deepEqual(
          calls,
          names.map((name) => [
            "release",
            "download",
            "v0.1.0",
            "--repo",
            repo,
            "--pattern",
            name,
            "--output",
            join(stage, name),
          ]),
        );
      };
      const latest = await runInstaller();
      assert.equal(latest.code, 0, latest.stderr);
      assert.equal(latest.stdout.trim(), "runtime invoked");
      const [first, ...downloads] = await records();
      assert.deepEqual(first, view);
      assertDownloads(downloads, ["SHA256SUMS", archive]);

      for (const tag of ["0.1.0", "vv0.1.0", "v0.1.0/a", "v0.1.0\nextra", ""]) {
        const invalid = await runInstaller([], { MEMNIVE_TEST_TAG: tag });
        assert.equal(invalid.code, 64, invalid.stderr);
        assert.equal(invalid.stdout, "");
        assert.deepEqual(await records(), [view]);
      }

      for (const operation of ["view", "download"]) {
        const failed = await runInstaller(operation === "view" ? [] : pinned, {
          MEMNIVE_TEST_FAIL: operation,
        });
        assert.equal(failed.code, 70, failed.stderr);
        assert.match(failed.stderr, /release not found/u);
        assert.equal(failed.stdout, "");
        if (operation === "view") assert.deepEqual(await records(), [view]);
        else assertDownloads(await records(), ["SHA256SUMS"]);
      }

      const local = await runInstaller([...pinned, config.local, assets]);
      assert.equal(local.code, 0, local.stderr);
      assert.equal(local.stdout.trim(), "runtime invoked");
      assert.deepEqual(await records(), []);

      await writeFile(join(assets, archive), "bad archive");
      const mismatch = await runInstaller(pinned);
      assert.equal(mismatch.code, 78, mismatch.stderr);
      assert.ok(
        mismatch.stderr.toLowerCase().includes(`checksum failed: ${archive}`),
      );
      assert.equal(mismatch.stdout, "");
      assertDownloads(await records(), ["SHA256SUMS", archive]);
      await checksum();
      const corrupt = await runInstaller(pinned);
      assert.equal(corrupt.code, 70, corrupt.stderr);
      assert.match(corrupt.stderr, /extract/iu);
      assert.equal(corrupt.stdout, "");
      if (!windows) {
        await rm(join(bin, "tar"));
        const missingTar = await runInstaller(pinned);
        assert.equal(missingTar.code, 70, missingTar.stderr);
        assert.match(missingTar.stderr, /tar is required/iu);
      }
    },
  );
}
