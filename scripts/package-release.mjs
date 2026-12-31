import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import os from "node:os";
import { execFileSync, spawnSync } from "node:child_process";
import {
  mkdtempSync,
  renameSync,
  rmSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { parseArgs } from "node:util";
import { createRequire } from "node:module";

const root = resolve(import.meta.dirname, "..");
export const targets = [
  "darwin-arm64",
  "linux-arm64",
  "linux-x64",
  "win32-x64",
];
export const digest = (bytes) =>
  createHash("sha256").update(bytes).digest("hex");

export function checksums(names, digestFor) {
  return names.map((name) => `${digestFor(name)}  ${name}\n`).join("");
}

function runAtRoot(command, args, environment) {
  const result = spawnSync(command, args, {
    cwd: root,
    env: environment,
    maxBuffer: 64 * 1024 * 1024,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, `${command} failed: ${result.stderr}`);
  return result.stdout;
}

function noticeFiles(folder, extra = [], maxSize = Infinity) {
  const files = new Set(
    readdirSync(folder).filter((name) =>
      /^(?:licen[cs]e|copying|notice|copyright)(?:[._-].*)?$/iu.test(name),
    ),
  );
  for (const name of extra) files.add(name);
  return [...files].flatMap((name) => {
    const path = resolve(folder, name);
    const inside = relative(folder, path);
    if (inside.startsWith("..") || isAbsolute(inside)) return [];
    const stat = lstatSync(path);
    if (!stat.isFile() || stat.isSymbolicLink() || stat.size > maxSize)
      return [];
    return [{ path: name, text: readFileSync(path, "utf8") }];
  });
}

export function collectCargoNotices(environment = process.env) {
  const { packages } = JSON.parse(
    runAtRoot(
      "cargo",
      ["metadata", "--locked", "--all-features", "--format-version", "1"],
      environment,
    ).toString(),
  );
  return packages.map((pkg) => {
    const extra = pkg.license_file ? [pkg.license_file] : [];
    // The dictionary crate vendors IPADIC and its notice under vendor/
    // without declaring a package license in Cargo metadata.
    if (pkg.name === "memnive-ipadic") extra.push("vendor/NOTICE.txt");
    return {
      name: pkg.name,
      version: pkg.version,
      license: pkg.license ?? null,
      notices: noticeFiles(dirname(pkg.manifest_path), extra, 1024 * 1024),
    };
  });
}

export function assertBinaryTarget(bytes, target) {
  const arm = target.endsWith("arm64");
  if (target.startsWith("darwin")) {
    assert.equal(
      bytes.readUInt32LE(0),
      0xfeedfacf,
      "expected a Mach-O executable",
    );
    assert.equal(
      bytes.readUInt32LE(4),
      arm ? 0x0100000c : 0x01000007,
      "Mach-O CPU differs from target",
    );
  } else if (target.startsWith("linux")) {
    assert.equal(
      bytes.subarray(0, 6).toString("hex"),
      "7f454c460201",
      "expected 64-bit little-endian ELF",
    );
    assert.equal(
      bytes.readUInt16LE(18),
      arm ? 183 : 62,
      "ELF CPU differs from target",
    );
  } else {
    assert.equal(bytes.subarray(0, 2).toString(), "MZ");
    const pe = bytes.readUInt32LE(60);
    assert.equal(bytes.subarray(pe, pe + 4).toString("hex"), "50450000");
    assert.equal(
      bytes.readUInt16LE(pe + 4),
      0x8664,
      "PE CPU differs from target",
    );
  }
}
function minimumOs(binary) {
  if (process.platform === "darwin") {
    const commands = runAtRoot("otool", ["-l", binary]).toString();
    return `macOS ${/\bminos\s+([0-9.]+)/u.exec(commands)?.[1] ?? /\bversion\s+([0-9.]+)/u.exec(commands)?.[1] ?? "15.0 (native runner baseline)"}`;
  } else if (process.platform === "linux") {
    const symbols = runAtRoot("objdump", ["-T", binary]).toString();
    const maximum = (prefix) =>
      [...symbols.matchAll(new RegExp(`${prefix}_([0-9.]+)`, "gu"))]
        .map((m) => m[1])
        .sort((a, b) => {
          const av = a.split(".").map(Number),
            bv = b.split(".").map(Number);
          for (let i = 0; i < Math.max(av.length, bv.length); i++) {
            const n = (av[i] ?? 0) - (bv[i] ?? 0);
            if (n) return n;
          }
          return 0;
        })
        .at(-1);
    return `Linux glibc ${maximum("GLIBC")}; libstdc++ GLIBCXX ${maximum("GLIBCXX") ?? "not required"}`;
  } else {
    return `Windows ${os.release()} x64 native build host; older Windows qualification pending`;
  }
}

export function collectNotices() {
  const notices = collectCargoNotices();
  // These are the third-party entry points in the bundled Dashboard. Include
  // their installed dependency closure (not development-only build tools).
  const npmSeen = new Set();
  function dashboardNotices(name, from) {
    const packageFile = createRequire(from).resolve(`${name}/package.json`);
    const pkg = JSON.parse(readFileSync(packageFile, "utf8"));
    const id = `${pkg.name}@${pkg.version}`;
    if (npmSeen.has(id)) return;
    npmSeen.add(id);
    notices.push({
      name: `npm:${pkg.name}`,
      version: pkg.version,
      license: pkg.license ?? null,
      notices: noticeFiles(dirname(packageFile)),
    });
    for (const dependency of Object.keys(pkg.dependencies ?? {})) {
      dashboardNotices(dependency, packageFile);
    }
  }
  for (const name of ["marked", "react", "react-dom"])
    dashboardNotices(name, join(root, "package.json"));
  dashboardNotices("zod", join(root, "contracts/package.json"));
  const noticesBytes = Buffer.from(
    `${JSON.stringify({ schemaVersion: 1, packages: notices }, null, 2)}\n`,
  );
  assert.ok(noticesBytes.length <= 16 * 1024 * 1024);
  return noticesBytes;
}

const manifestName = "memnive-binary-manifest.v2.json";
const noticesName = "third-party-notices.json";
export const archiveName = (version, target) =>
  `memnive-${version}-${target}.tar.gz`;

export function verifyArchiveSize(path) {
  const stat = lstatSync(path);
  assert.ok(stat.isFile(), "release archive must be a regular file: " + path);
  assert.ok(
    stat.size <= 256 * 1024 * 1024,
    `release archive exceeds the 256 MiB installer limit: ${path}`,
  );
}

export function readArchiveManifest(directory, name) {
  verifyArchiveSize(join(directory, name));
  return JSON.parse(
    execFileSync("tar", ["-xOzf", name, manifestName], { cwd: directory }),
  );
}

export function verifyArchiveManifest(
  manifest,
  { version, commitSha, preview, target },
) {
  const stale = `${archiveName(version, target)} was built from another commit; delete the draft release and build every target again`;
  // A local preview has no draft to replace. Keep the individual assertion details.
  const check = preview
    ? assert.equal
    : (actual, expected) => assert.equal(actual, expected, stale);
  check(manifest.schemaVersion, 2);
  check(manifest.version, version);
  check(manifest.gitTag, `v${version}`);
  assert.equal(manifest.commitSha, commitSha, stale);
  check(manifest.preview, preview);
  check(manifest.artifacts?.length, 1);
  check(manifest.artifacts[0]?.target, target);
}

function releaseCommit(version, preview) {
  assert.match(version, /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/u);
  const git = (...args) => runAtRoot("git", args).toString().trim();
  const head = git("rev-parse", "HEAD");
  if (!preview) {
    assert.equal(
      git("rev-parse", `refs/tags/v${version}^{commit}`),
      head,
      "release generation must run from the release tag checkout",
    );
    git("diff", "--quiet", "HEAD", "--");
  }
  return head;
}

export function packageArchive({
  binary,
  desktop,
  output,
  preview = false,
  notices: providedNotices,
}) {
  const target = `${process.platform}-${process.arch}`;
  assert.ok(targets.includes(target));
  binary = resolve(binary);
  desktop = resolve(desktop);
  function readBinary(file) {
    const stat = lstatSync(file);
    assert.ok(stat.isFile() && stat.size > 0 && stat.size <= 512 * 1024 * 1024);
    const bytes = readFileSync(file);
    assertBinaryTarget(bytes, target);
    return bytes;
  }
  const cli = readBinary(binary);
  const app = readBinary(desktop);
  const version = runAtRoot(binary, ["--version"]).toString().trim();
  const commitSha = releaseCommit(version, preview);
  if (!preview) {
    const probe = JSON.parse(runAtRoot(binary, ["__probe"]));
    assert.equal(probe.debugAssertions, false, "release builds only");
    assert.equal(probe.dashboardHttp, true);
    assert.equal(probe.dashboardAssets.length, 5);
  }
  const minimum = preview
    ? "Unverified preview build"
    : `${minimumOs(binary)}; Desktop: ${minimumOs(desktop)}`;
  assert.ok(minimum.length <= 256);
  const notices = providedNotices ?? collectNotices();
  assert.ok(Buffer.isBuffer(notices) && notices.length <= 16 * 1024 * 1024);
  const suffix = `${version}-${target}${process.platform === "win32" ? ".exe" : ""}`;
  const artifact = {
    target,
    path: `memnive-${suffix}`,
    sha256: digest(cli),
    size: cli.length,
    minimumOs: minimum,
    desktop: {
      path: `memnive-desktop-${suffix}`,
      sha256: digest(app),
      size: app.length,
    },
  };
  const manifest = {
    schemaVersion: 2,
    format: "memnive-rust-binary",
    version,
    gitTag: `v${version}`,
    commitSha,
    // Packaging the same build again must give the same release.
    createdAt: runAtRoot("git", ["show", "-s", "--format=%cI", commitSha])
      .toString()
      .trim(),
    preview,
    artifacts: [artifact],
    noticesSha256: digest(notices),
  };
  const archive = archiveName(version, target);
  mkdirSync(output, { recursive: true });
  const stage = mkdtempSync(join(output, ".package-"));
  try {
    writeFileSync(join(stage, artifact.path), cli, { mode: 0o700 });
    writeFileSync(join(stage, artifact.desktop.path), app, { mode: 0o700 });
    writeFileSync(
      join(stage, manifestName),
      `${JSON.stringify(manifest, null, 2)}\n`,
    );
    writeFileSync(join(stage, noticesName), notices);
    execFileSync(
      "tar",
      [
        "-czf",
        archive,
        artifact.path,
        artifact.desktop.path,
        manifestName,
        noticesName,
      ],
      {
        cwd: stage,
        env: { ...process.env, COPYFILE_DISABLE: "1" },
      },
    );
    verifyArchiveSize(join(stage, archive));
    renameSync(join(stage, archive), join(output, archive));
    verifyArchiveSize(join(output, archive));
    return archive;
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

export function writeInstaller({ output, repository, name, from = root }) {
  assert.ok(name === "install.sh" || name === "install.ps1");
  assert.match(repository, /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/u);
  const template = readFileSync(join(from, name), "utf8").replaceAll(
    "@MEMNIVE_RELEASE_REPOSITORY@",
    repository,
  );
  assert.doesNotMatch(template, /@MEMNIVE_RELEASE_[A-Z_]+@/u);
  writeFileSync(join(output, name), template, {
    mode: name.endsWith(".sh") ? 0o700 : 0o600,
  });
}

export function writeInstallers({ output, repository, preview = false }) {
  assert.match(repository, /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/u);
  const archives = readdirSync(output)
    .filter((name) => name.startsWith("memnive-") && name.endsWith(".tar.gz"))
    .sort();
  assert.ok(archives.length, "no release archives");
  const manifests = archives.map((name) => readArchiveManifest(output, name));
  const { version } = manifests[0];
  const commitSha = releaseCommit(version, preview);
  const expectedTargets = preview
    ? targets.filter((target) =>
        archives.includes(archiveName(version, target)),
      )
    : targets;
  assert.deepEqual(
    archives,
    expectedTargets.map((target) => archiveName(version, target)),
  );
  for (const [index, manifest] of manifests.entries()) {
    verifyArchiveManifest(manifest, {
      version,
      commitSha,
      preview,
      target: expectedTargets[index],
    });
  }
  const installers = ["install.sh", "install.ps1"];
  for (const name of installers) writeInstaller({ output, repository, name });
  const sums = checksums([...installers, ...archives], (name) =>
    digest(readFileSync(join(output, name))),
  );
  writeFileSync(join(output, "SHA256SUMS"), sums);
}

if (import.meta.main) {
  const { values } = parseArgs({
    options: {
      binary: { type: "string" },
      desktop: { type: "string" },
      output: { type: "string" },
    },
  });
  assert.ok(values.output, "--output is required");
  assert.ok(
    values.binary && values.desktop,
    "--binary and --desktop are required together",
  );
  packageArchive(values);
}
