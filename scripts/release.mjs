// Upload this host's archives and installer for a pushed tag, sync checksums,
// and verify the complete draft on whichever machine finishes last.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import {
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { buildNativeBinaries } from "./native-build.mjs";
import {
  archiveName,
  checksums,
  digest,
  readArchiveManifest,
  targets,
  verifyArchiveManifest,
  writeInstaller,
} from "./package-release.mjs";

const [tag, mode] = process.argv.slice(2);
assert.ok(
  (process.argv.length === 3 || process.argv.length === 4) &&
    /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/u.test(tag),
  "usage: node scripts/release.mjs v<version> [--build-only|--publish-draft]",
);
assert.ok(
  mode === undefined || ["--build-only", "--publish-draft"].includes(mode),
  `unknown release mode: ${mode}`,
);
const host = `${process.platform}-${process.arch}`;
const windows = host === "win32-x64";
// Each target has one machine. Linux targets are built in containers.
const builds = {
  "darwin-arm64": ["darwin-arm64", "linux-arm64"],
  "linux-arm64": ["linux-arm64"],
  "linux-x64": ["linux-x64"],
  "win32-x64": ["win32-x64"],
}[host];
assert.ok(
  builds,
  `Unsupported host ${host}. Run on an Apple Silicon Mac, x64 Linux or x64 Windows.`,
);
process.chdir(resolve(import.meta.dirname, ".."));
const source = resolve("target/release-source");
const output = resolve("target/release-assets");
// Outlives the checkout, so a release compiles only what changed since the last
// one. The new checkout's files are always newer than the builds kept here, so
// Cargo rebuilds the workspace crates. Ordinary builds must not share it: they
// could take a binary of the tag for one of the working tree.
const cargoTarget = resolve("target/release-target");
const version = tag.slice(1);
const ref = `refs/tags/${tag}`;
const archive = (target) => archiveName(version, target);
const remove = (path) =>
  rmSync(path, { recursive: true, force: true, maxRetries: 3 });
const run = (command, args, options = {}) =>
  execFileSync(command, args, { stdio: "inherit", ...options });
const read = (command, args, options = {}) =>
  execFileSync(command, args, {
    encoding: "utf8",
    stdio: "pipe",
    ...options,
  }).trim();

function draft(create = false) {
  let release;
  try {
    release = JSON.parse(
      read("gh", ["release", "view", tag, "--json", "isDraft,assets"]),
    );
  } catch (error) {
    if (!create || error.stderr?.trim() !== "release not found") throw error;
    run("gh", [
      "release",
      "create",
      tag,
      "--draft",
      "--verify-tag",
      "--title",
      tag,
      "--notes-from-tag",
    ]);
    return draft();
  }
  assert.equal(release.isDraft, true, `${tag} is already published`);
  const uploaded = new Map();
  for (const asset of release.assets) {
    if (asset.state !== "uploaded") continue;
    assert.ok(
      /^sha256:[a-f0-9]{64}$/u.test(asset.digest),
      `gh must report asset digests for ${asset.name}; update gh`,
    );
    uploaded.set(asset.name, asset.digest.slice(7));
  }
  return uploaded;
}
function upload(name) {
  draft();
  // A tag moved during the build has a new draft, which must not get this one.
  assert.equal(
    read("git", ["ls-remote", "origin", ref]).split(/\s/u)[0],
    read("git", ["rev-parse", ref]),
    `${tag} changed on origin during the build; run this command again`,
  );
  const file = join(output, name);
  run("gh", ["release", "upload", tag, "--clobber", file]);
  if (name !== "SHA256SUMS") {
    assert.equal(
      draft().get(name),
      digest(readFileSync(file)),
      `Uploaded ${name} does not match the local file`,
    );
  }
}
function syncChecksums() {
  // Another host may replace the checksums or add a file during our upload.
  for (let attempt = 0; attempt <= 10; attempt++) {
    const assets = draft();
    const names = [...assets.keys()]
      .filter((name) => name !== "SHA256SUMS")
      .sort();
    const sums = checksums(names, (name) => assets.get(name));
    if (assets.get("SHA256SUMS") === digest(sums)) return assets;
    if (attempt === 10) break;
    writeFileSync(join(output, "SHA256SUMS"), sums);
    upload("SHA256SUMS");
  }
  throw new Error("Could not sync SHA256SUMS; run this command again");
}
function verifyArchives() {
  const commitSha = read("git", ["rev-parse", `${ref}^{commit}`]);
  const dir = mkdtempSync(join(tmpdir(), "memnive-archives-"));
  try {
    run("gh", [
      "release",
      "download",
      tag,
      "--dir",
      dir,
      ...targets.flatMap((target) => ["--pattern", archive(target)]),
    ]);
    for (const target of targets) {
      const manifest = readArchiveManifest(dir, archive(target));
      verifyArchiveManifest(manifest, {
        version,
        commitSha,
        preview: false,
        target,
      });
    }
  } finally {
    remove(dir);
  }
}
function linuxBuildEnv() {
  // Tagged build scripts invoke docker directly, including those in older tags.
  const docker = spawnSync("docker", ["info"], { encoding: "utf8" });
  if (docker.status === 0) return process.env;
  const podman = spawnSync(
    "podman",
    ["info", "--format", "{{.Host.Security.SELinuxEnabled}}"],
    { encoding: "utf8" },
  );
  if (podman.status !== 0) {
    const reason = (result) => result.error?.message ?? result.stderr.trim();
    throw new Error(
      `Linux builds require Docker or Podman.\nDocker: ${reason(docker)}\nPodman: ${reason(podman)}`,
    );
  }
  console.log("Using Podman for the Linux build.");
  return {
    ...process.env,
    PATH: `${resolve("scripts/podman")}:${process.env.PATH}`,
    MEMNIVE_PODMAN_SELINUX:
      process.platform === "linux" ? podman.stdout.trim() : "false",
  };
}
function buildNative(cwd = source) {
  // The release tests run a Python stand-in for Codex on Windows.
  if (windows) run("python.exe", ["--version"]);
  const { binary, desktop } = buildNativeBinaries({ cwd, cargoTarget });
  // Older tags read HOME even when probing a test binary with --version.
  const testEnv = {
    ...process.env,
    CARGO_TARGET_DIR: cargoTarget,
    MEMNIVE_RUST_TEST_BINARY: binary,
  };
  if (windows) testEnv.HOME ??= process.env.USERPROFILE;
  run(
    process.execPath,
    [
      "--test",
      "--test-concurrency=1",
      "test/release/installer.test.mjs",
      "test/release/rust-release.test.mjs",
    ],
    { cwd, env: testEnv },
  );
  run(
    process.execPath,
    [
      "scripts/package-release.mjs",
      "--binary",
      binary,
      "--desktop",
      desktop,
      "--output",
      output,
    ],
    { cwd },
  );
}
function trialInstall() {
  const home = mkdtempSync(join(tmpdir(), "memnive-trial-"));
  const directory = mkdtempSync(join(tmpdir(), "memnive-trial-release-"));
  const trialEnv = { ...process.env };
  delete trialEnv.GH_TOKEN;
  delete trialEnv.GITHUB_TOKEN;
  try {
    run("gh", [
      "release",
      "download",
      tag,
      "--dir",
      directory,
      "--pattern",
      "SHA256SUMS",
      "--pattern",
      archive(host),
    ]);
    run(
      "sh",
      [
        join(output, "install.sh"),
        "--release-directory",
        directory,
        "--version",
        version,
        "--home",
        home,
        "--yes",
      ],
      { env: trialEnv },
    );
    const installed = join(home, ".local/bin/memnive");
    assert.equal(read(installed, ["--version"], { env: trialEnv }), version);
  } finally {
    remove(home);
    remove(directory);
  }
}

if (mode === "--build-only") {
  mkdirSync(output, { recursive: true });
  const linux = host.startsWith("linux-");
  const linuxEnv = linux ? linuxBuildEnv() : undefined;
  for (const target of builds) {
    if (target.startsWith("linux-")) {
      run("sh", ["scripts/build-linux-release.sh", target, output], {
        env: linuxEnv,
      });
    } else {
      buildNative(process.cwd());
    }
  }
  const repository = process.env.GITHUB_REPOSITORY || "sabit63/memnive";
  if (host === "linux-x64" || windows) {
    writeInstaller({
      output,
      repository,
      name: windows ? "install.ps1" : "install.sh",
      from: process.cwd(),
    });
  }
  console.log(`Built release assets for ${host} into ${output}.`);
  process.exit(0);
}

if (mode === "--publish-draft") {
  const commitSha = read("git", ["rev-parse", `${ref}^{commit}`]);
  for (const file of readdirSync(output).filter((name) =>
    name.endsWith(".tar.gz"),
  )) {
    const manifest = readArchiveManifest(output, file);
    const target = targets.find((candidate) => file === archive(candidate));
    assert.ok(target, `Unexpected release archive: ${file}`);
    verifyArchiveManifest(manifest, {
      version,
      commitSha,
      preview: false,
      target,
    });
  }
  draft(true);
  const files = readdirSync(output).filter(
    (name) =>
      name.endsWith(".tar.gz") || ["install.sh", "install.ps1"].includes(name),
  );
  assert.ok(
    files.some((name) => name.endsWith(".tar.gz")),
    "No release archives were provided",
  );
  for (const file of files) upload(file);
  syncChecksums();
  if (!windows) trialInstall();
  console.log(`Draft release ${tag} assets were published and verified.`);
  process.exit(0);
}

run("git", ["fetch", "--no-tags", "origin", `+${ref}:${ref}`]);
const uploaded = draft(true);
const needed = builds.filter((target) => !uploaded.has(archive(target)));
const isLinux = (target) => target.startsWith("linux-");
const linuxEnv = needed.some(isLinux) ? linuxBuildEnv() : undefined;
remove(source);
// Podman may relabel the clone for SELinux. Keep its Git objects private.
run("git", [
  "clone",
  "--quiet",
  "--no-checkout",
  "--no-hardlinks",
  ".",
  source,
]);
run("git", ["checkout", "--quiet", "--detach", ref], { cwd: source });
mkdirSync(output, { recursive: true });
for (const target of needed) {
  rmSync(join(output, archive(target)), { force: true });
  if (isLinux(target))
    run("sh", ["scripts/build-linux-release.sh", target, output], {
      cwd: source,
      env: linuxEnv,
    });
  else buildNative();
  upload(archive(target));
}
const repository = read("gh", [
  "repo",
  "view",
  "--json",
  "nameWithOwner",
  "--jq",
  ".nameWithOwner",
]);
const name = windows ? "install.ps1" : "install.sh";
writeInstaller({ output, repository, name, from: source });
upload(name);
const assets = syncChecksums();
if (!windows) trialInstall();

const missing = targets.filter((target) => !assets.has(archive(target)));
for (const file of ["install.sh", "install.ps1", "SHA256SUMS"])
  if (!assets.has(file)) missing.push(file);
if (missing.length) {
  console.log(`Not on the draft yet: ${missing.join(", ")}.`);
} else {
  verifyArchives();
  console.log(
    `Draft ready. Publish with gh release edit ${tag} --draft=false --latest`,
  );
}
