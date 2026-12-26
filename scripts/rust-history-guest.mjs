// Build-time tooling only. The published executable embeds the typed guest.
import { execFile, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync } from "node:fs";
import {
  chmod,
  copyFile,
  mkdir,
  readdir,
  readFile,
  unlink,
  writeFile,
} from "node:fs/promises";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { parseArgs, promisify } from "node:util";

function collectRustFiles(dir, out) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      collectRustFiles(full, out);
    } else if (entry.isFile() && entry.name.endsWith(".rs")) {
      out.push(full);
    }
  }
}

function remapToPosix(filePath, remaps) {
  let mapped = filePath;
  const lower = filePath.toLowerCase();
  for (let i = remaps.length - 1; i >= 0; i -= 1) {
    const { from, to } = remaps[i];
    const trimmedFrom = from.replace(/[\\/]+$/, "");
    const fromLower = trimmedFrom.toLowerCase();
    if (lower === fromLower) {
      mapped = to;
      break;
    }
    if (
      lower.startsWith(`${fromLower}\\`) ||
      lower.startsWith(`${fromLower}/`)
    ) {
      const rest = filePath.slice(trimmedFrom.length);
      mapped = `${to.replace(/[\\/]+$/, "")}${rest}`;
      break;
    }
  }
  return mapped.replaceAll("\\", "/");
}

if (process.argv[2] === "--rustc-wrapper") {
  const [rustc, ...rest] = process.argv.slice(3);
  if (!rustc) {
    console.error("Missing rustc executable for --rustc-wrapper");
    process.exit(2);
  }
  let isWasm = false;
  let crateName = "";
  const crateTypes = [];
  const remaps = [];
  const sourceRoots = [];
  for (let i = 0; i < rest.length; i += 1) {
    const arg = rest[i];
    if (arg === "--target" && rest[i + 1] === "wasm32-unknown-unknown") {
      isWasm = true;
      i += 1;
    } else if (arg === "--crate-name" && rest[i + 1]) {
      crateName = rest[i + 1];
      i += 1;
    } else if (arg === "--crate-type" && rest[i + 1]) {
      crateTypes.push(rest[i + 1]);
      i += 1;
    } else if (arg === "--remap-path-prefix" && rest[i + 1]) {
      const spec = rest[i + 1];
      const eq = spec.lastIndexOf("=");
      if (eq > 0) {
        remaps.push({ from: spec.slice(0, eq), to: spec.slice(eq + 1) });
      }
      i += 1;
    } else if (arg.startsWith("--remap-path-prefix=")) {
      const spec = arg.slice("--remap-path-prefix=".length);
      const eq = spec.lastIndexOf("=");
      if (eq > 0) {
        remaps.push({ from: spec.slice(0, eq), to: spec.slice(eq + 1) });
      }
    } else if (
      !arg.startsWith("-") &&
      !arg.startsWith("@") &&
      arg.endsWith(".rs") &&
      existsSync(arg)
    ) {
      sourceRoots.push(arg);
    }
  }
  let forwarded = rest;
  if (isWasm && crateName) {
    // Host-dependent build scripts and proc-macros vary Cargo's -C metadata
    // hash across OSes, which changes Wasm symbol ordering even when stripped.
    const parts = [
      process.env.CARGO_PKG_NAME || crateName,
      crateName,
      process.env.CARGO_PKG_VERSION || "0",
      ...crateTypes.sort(),
    ];
    const metadata = parts.join("-");
    forwarded = [];
    for (let i = 0; i < rest.length; i += 1) {
      if (rest[i] === "-C" && rest[i + 1]?.startsWith("metadata=")) {
        forwarded.push("-C", `metadata=${metadata}`);
        i += 1;
      } else if (rest[i].startsWith("-Cmetadata=")) {
        forwarded.push(`-Cmetadata=${metadata}`);
      } else {
        forwarded.push(rest[i]);
      }
    }
    if (process.platform === "win32") {
      // Normalize Windows backslashes in embedded panic file paths so Wasm
      // output matches POSIX hosts byte-for-byte.
      const files = new Set(sourceRoots);
      for (const sourceRoot of sourceRoots) {
        const list = [];
        collectRustFiles(dirname(sourceRoot), list);
        for (const file of list) {
          files.add(file);
        }
      }
      if (process.env.OUT_DIR && existsSync(process.env.OUT_DIR)) {
        const list = [];
        collectRustFiles(process.env.OUT_DIR, list);
        for (const file of list) {
          files.add(file);
        }
      }
      for (const file of files) {
        const posix = remapToPosix(file, remaps);
        if (posix !== file) {
          forwarded.push(`--remap-path-prefix=${file}=${posix}`);
        }
      }
    }
  }
  const result = spawnSync(rustc, forwarded, { stdio: "inherit" });
  if (result.error) {
    console.error(result.error);
    process.exit(1);
  }
  process.exit(result.status ?? 1);
}

const root = resolve(import.meta.dirname, "..");
const { values } = parseArgs({
  options: {
    check: { type: "boolean" },
    "wasm-rustc": { type: "string" },
    "build-std": { type: "boolean" },
    "wasm-linker": { type: "string" },
  },
});
const run = promisify(execFile);
const rustc = values["wasm-rustc"]
  ? resolve(values["wasm-rustc"])
  : process.env.RUSTC || "rustc";
const { stdout } = await run(rustc, ["--print", "sysroot"], { cwd: root });
const sysroot = stdout.trimEnd();
const { stdout: version } = await run(rustc, ["-vV"], { cwd: root });
const hash = version.match(/^commit-hash: ([0-9a-f]{40})$/m)?.[1];
if (!hash) {
  throw new Error(`Missing or unknown commit-hash in ${rustc} -vV`);
}
const cargoHome = resolve(
  root,
  process.env.CARGO_HOME || resolve(homedir(), ".cargo"),
);

// Match rustc's paths without rust-src. The last matching prefix wins.
const flags = [
  [root, "/history-guest"],
  [cargoHome, "/cargo"],
  [sysroot, "/sysroot"],
  [resolve(sysroot, "lib/rustlib/src/rust"), `/rustc/${hash}`],
]
  .sort(([a], [b]) => a.length - b.length)
  .map(([from, to]) => `--remap-path-prefix=${from}=${to}`);

const targetDir = resolve(root, "target/history-guest");
await mkdir(targetDir, { recursive: true });
const selfPath = resolve(import.meta.filename);
const isWindows = process.platform === "win32";
const escapeCmd = (value) => value.replaceAll("%", "%%");
const wrapperContent = isWindows
  ? `@echo off\r\n"${escapeCmd(process.execPath)}" "${escapeCmd(selfPath)}" --rustc-wrapper %*\r\n`
  : `#!/bin/sh\nexec '${process.execPath.replaceAll("'", "'\\''")}' '${selfPath.replaceAll("'", "'\\''")}' --rustc-wrapper "$@"\n`;
const wrapperHash = createHash("sha256")
  .update(await readFile(selfPath))
  .update("\0")
  .update(wrapperContent)
  .digest("hex")
  .slice(0, 12);
const wrapperName = `rustc-wrapper-${wrapperHash}.${isWindows ? "cmd" : "sh"}`;
const wrapperPath = resolve(targetDir, wrapperName);
const currentWrapper = await readFile(wrapperPath, "utf8").catch(() => null);
if (currentWrapper !== wrapperContent) {
  await writeFile(wrapperPath, wrapperContent, "utf8");
  if (!isWindows) {
    await chmod(wrapperPath, 0o755);
  }
}
for (const entry of await readdir(targetDir)) {
  if (entry.startsWith("rustc-wrapper") && entry !== basename(wrapperPath)) {
    await unlink(resolve(targetDir, entry)).catch(() => {});
  }
}

// Keep the embedded guest independent of caller-supplied compiler flags.
const env = { ...process.env };
delete env.RUSTFLAGS;
delete env.RUSTC_WORKSPACE_WRAPPER;

await run(
  "cargo",
  [
    "build",
    "--locked",
    "-p",
    "memnive-history-guest",
    "--profile",
    "wasm-release",
    "--target",
    "wasm32-unknown-unknown",
    ...(values["build-std"] ? ["-Z", "build-std=std,panic_abort"] : []),
  ],
  {
    cwd: root,
    env: {
      ...env,
      CARGO_TARGET_DIR: targetDir,
      RUSTC_WRAPPER: wrapperPath,
      ...(values["wasm-rustc"] ? { RUSTC: rustc } : {}),
      CARGO_ENCODED_RUSTFLAGS: flags.join("\x1f"),
      ...(values["build-std"] ? { RUSTC_BOOTSTRAP: "1" } : {}),
      ...(values["wasm-linker"]
        ? {
            CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_LINKER: resolve(
              values["wasm-linker"],
            ),
          }
        : {}),
    },
    timeout: 300000,
    maxBuffer: 16 * 1024 * 1024,
  },
);
const built = resolve(
  targetDir,
  "wasm32-unknown-unknown/wasm-release/memnive_history_guest.wasm",
);
const asset = resolve(root, "crates/memnive/assets/history-parser.wasm");
if (values.check) {
  const [generated, embedded] = await Promise.all([
    readFile(built),
    readFile(asset),
  ]);
  if (!generated.equals(embedded)) {
    console.error(`Embedded Wasm differs from the guest build: ${asset}`);
    process.exitCode = 1;
  }
} else {
  await mkdir(dirname(asset), { recursive: true });
  await copyFile(built, asset);
}
