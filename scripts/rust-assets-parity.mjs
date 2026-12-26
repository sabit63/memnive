import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmod,
  copyFile,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { promisify } from "node:util";
import { buildDashboardAssets } from "../packages/dashboard/build.mjs";

const root = resolve(import.meta.dirname, "..");
const run = promisify(execFile);
const temporary = await mkdtemp(join(tmpdir(), "memnive-assets-"));
const source = join(temporary, "ui");
const isolated = join(temporary, "isolated");
const env = { ...process.env, MEMNIVE_DASHBOARD_ASSETS_DIR: source };
const cargo = (args) =>
  run("cargo", args, {
    cwd: root,
    env,
    timeout: 180_000,
    maxBuffer: 8 * 1024 * 1024,
  });
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
try {
  const built = await buildDashboardAssets({ outputDirectory: source });
  const files = [
    "index.html",
    "assets/manifest.json",
    `assets/${built.cssFile}`,
    `assets/${built.javascriptFile}`,
    "assets/icon.png",
  ];
  const expected = new Map(
    await Promise.all(
      files.map(async (path) => [path, await readFile(join(source, path))]),
    ),
  );
  const compiled = await cargo([
    "build",
    "--locked",
    "-p",
    "memnive",
    "--features",
    "cli,dashboard-assets",
    "--bin",
    "memnive",
    "--example",
    "embedded_assets",
    "--message-format=json",
  ]);
  const artifacts = compiled.stdout.trim().split("\n").map(JSON.parse);
  await mkdir(isolated);
  const executables = {};
  for (const name of ["memnive", "embedded_assets"]) {
    const artifact = artifacts.find(
      (v) =>
        v.reason === "compiler-artifact" &&
        v.target.name === name &&
        v.executable,
    );
    assert.ok(artifact, name);
    const target = join(
      isolated,
      name + (process.platform === "win32" ? ".exe" : ""),
    );
    await copyFile(artifact.executable, target);
    await chmod(target, 0o700);
    executables[name] = target;
  }
  // Corrupt generated input must fail the build, rather than shipping mixed UI.
  const manifest = JSON.parse(expected.get("assets/manifest.json"));
  const originalCss = expected.get(`assets/${built.cssFile}`);
  await writeFile(
    join(source, "assets", built.cssFile),
    Buffer.alloc(originalCss.length, 120),
  );
  await assert.rejects(
    cargo([
      "check",
      "--locked",
      "-p",
      "memnive",
      "--features",
      "dashboard-assets",
    ]),
    (e) => /Dashboard asset checksum/.test(e.stderr),
  );
  await writeFile(join(source, "assets", built.cssFile), originalCss);
  manifest.assets.css.file = "../../outside.css";
  await writeFile(
    join(source, "assets/manifest.json"),
    JSON.stringify(manifest),
  );
  await assert.rejects(
    cargo([
      "check",
      "--locked",
      "-p",
      "memnive",
      "--features",
      "dashboard-assets",
    ]),
    (e) => /outside.css/.test(e.stderr),
  );
  await rm(source, { recursive: true });
  // The library without UI builds even when the configured asset source is gone.
  await cargo([
    "check",
    "--locked",
    "-p",
    "memnive",
    "--no-default-features",
    "--lib",
  ]);
  const runtimeEnv = Object.fromEntries(
    Object.entries(process.env).filter(
      ([key]) => key.toUpperCase() !== "PATH" && !key.startsWith("MEMNIVE_"),
    ),
  );
  runtimeEnv.PATH = isolated;
  const options = {
    cwd: isolated,
    env: runtimeEnv,
    timeout: 15_000,
    maxBuffer: 8 * 1024 * 1024,
    encoding: "buffer",
  };
  for (const [path, bytes] of expected) {
    const result = await run(
      executables.embedded_assets,
      [`/${path}`],
      options,
    );
    assert.deepEqual(result.stdout, bytes, path);
  }
  assert.deepEqual(
    (await run(executables.embedded_assets, ["/"], options)).stdout,
    expected.get("index.html"),
  );
  for (const path of [
    "/assets/../index.html",
    "/assets/%2e%2e/index.html",
    "/not-present.js",
  ])
    await assert.rejects(
      run(executables.embedded_assets, [path], options),
      (e) => /asset not found/.test(String(e.stderr)),
    );
  const probe = JSON.parse(
    (await run(executables.memnive, ["__probe"], options)).stdout,
  );
  assert.equal(probe.debugAssertions, true);
  assert.deepEqual(
    probe.dashboardAssets,
    [...expected].map(([path, bytes]) => ({
      path: `/${path}`,
      bytes: bytes.length,
      sha256: sha256(bytes),
    })),
  );
  console.log(
    "Rust UI embedding passed: five UI assets match byte-for-byte without source files or Node in PATH; bad checksums and paths fail builds; library-only build needs no UI.",
  );
} finally {
  await rm(temporary, { recursive: true, force: true });
}
