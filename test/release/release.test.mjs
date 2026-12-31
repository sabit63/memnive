import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  symlinkSync,
  truncateSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import {
  verifyArchiveManifest,
  verifyArchiveSize,
} from "../../scripts/package-release.mjs";

const root = resolve(import.meta.dirname, "../..");

test("finished release archives may reach the 256 MiB installer limit", (t) => {
  const directory = mkdtempSync(join(tmpdir(), "archive-size-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const archive = join(directory, "release.tar.gz");
  const limit = 256 * 1024 * 1024;
  writeFileSync(archive, "");
  truncateSync(archive, limit);
  verifyArchiveSize(archive);
  assert.throws(() => verifyArchiveSize(directory), /regular file/u);
  if (process.platform !== "win32") {
    const link = join(directory, "link.tar.gz");
    symlinkSync(archive, link);
    assert.throws(() => verifyArchiveSize(link), /regular file/u);
  }
  truncateSync(archive, limit + 1);
  assert.throws(() => verifyArchiveSize(archive), /256 MiB installer limit/u);
});

test("each archive must match the requested build and only its own target", () => {
  const target = "linux-x64";
  const version = "1.2.3";
  const commitSha = "a".repeat(40);
  for (const preview of [true, false]) {
    const build = { version, commitSha, target, preview };
    const manifest = {
      schemaVersion: 2,
      version,
      gitTag: "v1.2.3",
      commitSha,
      preview,
      artifacts: [{ target }],
    };
    verifyArchiveManifest(manifest, build);
    for (const mismatch of [
      { schemaVersion: 1 },
      { version: "1.2.4" },
      { gitTag: "v1.2.4" },
      { commitSha: "b".repeat(40) },
      { preview: !preview },
      { artifacts: [] },
      { artifacts: [{ target: "linux-arm64" }] },
      { artifacts: [{ target }, { target: "linux-arm64" }] },
    ]) {
      assert.throws(
        () => verifyArchiveManifest({ ...manifest, ...mismatch }, build),
        assert.AssertionError,
      );
    }
  }
});

function ghStub() {
  const fs = require("node:fs"),
    path = require("node:path");
  const { FIXTURE, FAIL, PUBLISHED, PARTIAL } = process.env;
  const draft = path.join(FIXTURE, "draft");
  const resumed = path.join(FIXTURE, "resumed");
  const hash = (name) =>
    require("node:crypto")
      .createHash("sha256")
      .update(fs.readFileSync(path.join(draft, name)))
      .digest("hex");
  const args = process.argv.slice(2);
  const option = (flag) => args[args.indexOf(flag) + 1];
  if (args[0] === "repo") console.log("test/repo");
  else
    switch (args[1]) {
      case "view":
        if (FAIL || !fs.existsSync(draft)) {
          console.error(FAIL || "release not found");
          process.exit(1);
        }
        console.log(
          JSON.stringify({
            isDraft:
              !PUBLISHED &&
              !(
                process.env.PUBLISH_DURING_BUILD &&
                fs.existsSync(path.join(FIXTURE, "builds"))
              ),
            assets: fs.readdirSync(draft).map((name) => ({
              name,
              state:
                name === PARTIAL && !fs.existsSync(resumed)
                  ? "starter"
                  : "uploaded",
              digest:
                name === process.env.NO_DIGEST ? null : `sha256:${hash(name)}`,
            })),
          }),
        );
        break;
      case "create":
        if (
          !["--verify-tag", "--draft", "--notes-from-tag"].every((x) =>
            args.includes(x),
          ) ||
          option("--title") !== args[2]
        )
          process.exit(2);
        fs.mkdirSync(draft);
        break;
      case "upload":
        if (!args.includes("--clobber")) process.exit(2);
        for (const file of args.slice(3).filter((x) => x !== "--clobber")) {
          const name = path.basename(file);
          const destination = path.join(draft, name);
          fs.copyFileSync(file, destination);
          if (name === PARTIAL) fs.writeFileSync(resumed, name);
          if (name === process.env.CORRUPT)
            fs.appendFileSync(destination, "corrupt");
          if (name === "SHA256SUMS" && process.env.RACE) {
            const extra = path.join(draft, "extra");
            if (!fs.existsSync(extra))
              fs.writeFileSync(extra, "concurrent upload");
          }
        }
        break;
      case "download":
        args.forEach((arg, i) => {
          if (arg !== "--pattern") return;
          const name = args[i + 1];
          const destination = args.includes("--output")
            ? option("--output")
            : path.join(option("--dir"), name);
          if (!args.includes("--clobber") && fs.existsSync(destination)) {
            console.error(`file already exists: ${destination}`);
            process.exit(1);
          }
          fs.copyFileSync(path.join(draft, name), destination);
        });
        break;
      default:
        process.exit(3);
    }
}

test(
  "draft uploads resume by archive and finalize only matching builds",
  { skip: process.platform === "win32" },
  (t) => {
    const repo = mkdtempSync(join(tmpdir(), "mn-release-flow-"));
    t.after(() => rmSync(repo, { recursive: true, force: true }));
    const bin = join(repo, "bin");
    const draft = join(repo, "draft");
    const tagged = join(repo, "tagged");
    for (const dir of [
      bin,
      join(repo, "scripts/podman"),
      join(repo, "test/release"),
      join(tagged, "scripts"),
      join(tagged, "test/release"),
    ])
      mkdirSync(dir, { recursive: true });
    for (const file of [
      "scripts/release.mjs",
      "scripts/native-build.mjs",
      "scripts/package-release.mjs",
      "scripts/podman/docker",
    ])
      copyFileSync(join(root, file), join(repo, file));
    for (const file of ["install.sh", "install.ps1"]) {
      copyFileSync(join(root, file), join(tagged, file));
      copyFileSync(join(root, file), join(repo, file));
    }
    writeFileSync(
      join(repo, "host.mjs"),
      `
    const [platform, arch] = process.env.HOST.split("-");
    Object.defineProperty(process,"platform",{value:platform});
    Object.defineProperty(process,"arch",{value:arch});
  `,
    );
    const rustReleaseBody = `import assert from "node:assert/strict";
        const { HOST, HOME, USERPROFILE, MEMNIVE_RUST_TEST_BINARY } = process.env;
        const windows = HOST === "win32-x64";
        assert.ok(MEMNIVE_RUST_TEST_BINARY.endsWith(windows ? "/target/release-target/release/memnive.exe" : "/target/release-target/release/memnive"));
        if (windows) assert.equal(HOME, USERPROFILE);`;
    writeFileSync(
      join(tagged, "test/release/rust-release.test.mjs"),
      rustReleaseBody,
    );
    writeFileSync(
      join(repo, "test/release/rust-release.test.mjs"),
      rustReleaseBody,
    );
    const stub = (name, body) =>
      writeFileSync(join(bin, name), `#!/bin/sh\nset -eu\n${body}\n`, {
        mode: 0o755,
      });
    stub(
      "git",
      `
    case "$1" in
      fetch) test "$4" = "+refs/tags/v1.2.3:refs/tags/v1.2.3" ;;
      clone) test "$4" = --no-hardlinks; mkdir -p "$FIXTURE/target"; cp -R "$FIXTURE/tagged" "$6" ;;
      checkout|diff) ;;
      rev-parse)
        case "$2" in
          refs/tags/v1.2.3) echo "$TAG_SHA" ;;
          'refs/tags/v1.2.3^{commit}') echo "$SHA" ;;
          *) exit 1 ;;
        esac ;;
      ls-remote) printf '%s\\t%s\\n' "\${REMOTE_SHA:-$TAG_SHA}" "$3" ;;
      *) exit 1 ;;
    esac`,
    );
    const engineLog = join(repo, "engine");
    for (const engine of ["docker", "podman"])
      stub(
        engine,
        `
    if [ "$1" = info ]; then
      echo "${engine} info" >> "$FIXTURE/engine"
      if [ "${engine}" != "$AVAILABLE_ENGINE" ] && [ "$AVAILABLE_ENGINE" != both ]; then exit 1; fi
      if [ "$#" -gt 1 ]; then
        test "$2" = --format
        test "$3" = '{{.Host.Security.SELinuxEnabled}}'
        echo true
      fi
    else
      echo "${engine} $*" >> "$FIXTURE/engine"
    fi`,
      );
    stub(
      "uname",
      `case "$HOST:$1" in
      darwin-arm64:-s) echo Darwin ;;
      darwin-arm64:-m) echo arm64 ;;
      linux-x64:-s) echo Linux ;;
      linux-x64:-m) echo x86_64 ;;
      *) exit 1 ;;
    esac`,
    );
    stub("python.exe", 'test "$1" = --version');
    for (const tool of ["pnpm", "cargo"])
      stub(tool, 'echo "$0" >> "$FIXTURE/builds"');
    stub(
      "package",
      `
    echo "$1" >> "$FIXTURE/builds"
    name="memnive-1.2.3-$1"
    mkdir -p "$2"
    printf '{"schemaVersion":2,"version":"1.2.3","gitTag":"v1.2.3","preview":false,"commitSha":"%s","artifacts":[{"target":"%s"}]}' "$SHA" "$1" > memnive-binary-manifest.v2.json
    cat > "$name" <<'RUNTIME'
#!/bin/sh
set -eu
test -z "\${GH_TOKEN:-}"
test -z "\${GITHUB_TOKEN:-}"
test "$1" = __install-runtime
test "$6" = --home
test "$8" = --yes
echo "$7" > "$FIXTURE/trial"
mkdir -p "$7/.local/bin"
printf '#!/bin/sh\\nset -eu\\ntest -z "\${GH_TOKEN:-}" && test -z "\${GITHUB_TOKEN:-}"\\necho 1.2.3\\n' > "$7/.local/bin/memnive"
chmod +x "$7/.local/bin/memnive"
RUNTIME
    tar -czf "$2/$name.tar.gz" memnive-binary-manifest.v2.json "$name"
  `,
    );
    const buildLinuxScript = `set -e
docker build .
docker run -v "/a b:/repo:ro" -v /cache:/cargo -v /builds:/target -v /assets:/out image
package "$1" "$2"
`;
    writeFileSync(
      join(tagged, "scripts/build-linux-release.sh"),
      buildLinuxScript,
    );
    writeFileSync(
      join(repo, "scripts/build-linux-release.sh"),
      buildLinuxScript,
    );
    const packageStub = `
    import {execFileSync} from "node:child_process";
    const option = flag=>process.argv[process.argv.indexOf(flag)+1];
    const output=option("--output");
    execFileSync("package",[process.env.HOST,output]);
  `;
    writeFileSync(join(tagged, "scripts/package-release.mjs"), packageStub);
    writeFileSync(
      join(repo, "scripts/package-release-stub.mjs"),
      `import { execFileSync } from "node:child_process";
    import { fileURLToPath } from "node:url";
    export * from ${JSON.stringify(join(root, "scripts/package-release.mjs"))};
    if (process.argv[1] === fileURLToPath(import.meta.url)) {
      const option = (flag) => process.argv[process.argv.indexOf(flag) + 1];
      execFileSync("package", [process.env.HOST, option("--output")]);
    }
  `,
    );
    writeFileSync(join(bin, "gh"), `#!${process.execPath}\n(${ghStub})();\n`, {
      mode: 0o755,
    });
    const env = {
      ...process.env,
      // The simulated release starts its own node --test process.
      NODE_TEST_CONTEXT: undefined,
      PATH: `${bin}:/usr/bin:/bin`,
      FIXTURE: repo,
      HOST: "darwin-arm64",
      AVAILABLE_ENGINE: "both",
      SHA: "a".repeat(40),
      TAG_SHA: "c".repeat(40),
    };
    const release = (overrides = {}, tag = "v1.2.3", mode) =>
      spawnSync(
        process.execPath,
        [
          "--import",
          "./host.mjs",
          "scripts/release.mjs",
          tag,
          ...(mode ? [mode] : []),
        ],
        {
          cwd: repo,
          encoding: "utf8",
          env: { ...env, ...overrides },
        },
      );
    const success = (result) => {
      assert.equal(result.status, 0, result.stdout + result.stderr);
      return result.stdout;
    };
    const builds = join(repo, "builds");
    assert.notEqual(release({}, "1.2.3").status, 0);
    assert.notEqual(release({ HOST: "darwin-x64" }).status, 0);
    const failed = release({ FAIL: "authentication failed" });
    assert.notEqual(failed.status, 0);
    assert.match(failed.stderr, /authentication failed/u);
    assert.ok(!existsSync(draft));
    const unavailable = release({ AVAILABLE_ENGINE: "none" });
    assert.notEqual(unavailable.status, 0);
    assert.match(unavailable.stderr, /Linux builds require Docker or Podman/u);
    assert.ok(existsSync(draft));
    assert.notEqual(release({ PUBLISHED: "1" }).status, 0);
    assert.ok(!existsSync(builds));
    assert.notEqual(release({ PUBLISH_DURING_BUILD: "1" }).status, 0);
    assert.ok(existsSync(builds));
    assert.deepEqual(readdirSync(draft), []);
    assert.notEqual(release({ REMOTE_SHA: "b".repeat(40) }).status, 0);
    assert.deepEqual(readdirSync(draft), []);
    rmSync(engineLog);
    const waiting = success(release());
    assert.equal(
      readFileSync(engineLog, "utf8"),
      "docker info\ndocker build .\ndocker run -v /a b:/repo:ro -v /cache:/cargo -v /builds:/target -v /assets:/out image\n",
    );
    for (const missing of ["linux-x64", "win32-x64", "install.ps1"])
      assert.ok(waiting.includes(missing));
    const trial = join(repo, "trial");
    const checkTrial = () => {
      assert.ok(!existsSync(readFileSync(trial, "utf8").trim()));
      rmSync(trial);
    };
    checkTrial();
    const checkSums = () => {
      const sums = readFileSync(join(draft, "SHA256SUMS"), "utf8");
      assert.equal(
        sums,
        readdirSync(draft)
          .filter((name) => name !== "SHA256SUMS")
          .sort()
          .map((name) => {
            const digest = createHash("sha256")
              .update(readFileSync(join(draft, name)))
              .digest("hex");
            return `${digest}  ${name}\n`;
          })
          .join(""),
      );
      return sums;
    };
    const archive = (target) => `memnive-1.2.3-${target}.tar.gz`;
    const macFiles = [
      "SHA256SUMS",
      "install.sh",
      archive("darwin-arm64"),
      archive("linux-arm64"),
    ];
    assert.deepEqual(readdirSync(draft).sort(), macFiles);
    checkSums();
    rmSync(builds);
    rmSync(engineLog);
    success(release({ AVAILABLE_ENGINE: "none" }));
    assert.ok(!existsSync(engineLog));
    assert.ok(!existsSync(builds));
    success(release({ PARTIAL: archive("linux-arm64") }));
    rmSync(join(repo, "resumed"));
    assert.equal(readFileSync(builds, "utf8").trim(), "linux-arm64");
    rmSync(builds);
    checkTrial();
    const linux = { HOST: "linux-x64" };
    rmSync(engineLog);
    assert.match(
      success(release({ ...linux, AVAILABLE_ENGINE: "podman" })),
      /win32-x64/u,
    );
    assert.equal(
      readFileSync(engineLog, "utf8"),
      "docker info\npodman info\npodman build .\npodman run -v /a b:/repo:ro,Z -v /cache:/cargo:Z -v /builds:/target:Z -v /assets:/out:Z image\n",
    );
    assert.equal(readFileSync(builds, "utf8").trim(), "linux-x64");
    assert.deepEqual(readdirSync(draft).sort(), [
      ...macFiles,
      archive("linux-x64"),
    ]);
    checkSums();
    checkTrial();
    rmSync(join(draft, "SHA256SUMS"));
    success(release({ ...linux, RACE: "1" }));
    assert.ok(existsSync(join(draft, "extra")));
    checkSums();
    rmSync(join(draft, "extra"));
    checkTrial();

    const windows = {
      HOST: "win32-x64",
      comspec: "/bin/sh",
      HOME: undefined,
      USERPROFILE: repo,
      TEMP: repo,
    };
    success(
      spawnSync("package", ["win32-x64", draft], {
        cwd: repo,
        env: { ...env, SHA: "b".repeat(40) },
        encoding: "utf8",
      }),
    );
    const mismatch = release(windows);
    assert.notEqual(mismatch.status, 0);
    assert.match(
      mismatch.stderr,
      /win32-x64\.tar\.gz was built from another commit/u,
    );
    const publish = /gh release edit v1\.2\.3 --draft=false --latest/u;
    assert.match(
      success(release({ ...windows, PARTIAL: archive("win32-x64") })),
      publish,
    );
    assert.ok(!existsSync(trial));
    const built = success(
      release({ HOST: "linux-x64" }, "v1.2.3", "--build-only"),
    );
    assert.match(built, /Built release assets for linux-x64/u);
    const releaseAssets = join(repo, "target/release-assets");
    assert.ok(existsSync(join(releaseAssets, archive("linux-x64"))));
    assert.ok(existsSync(join(releaseAssets, "install.sh")));
    // Verify --build-only on Windows works without target/release-source.
    rmSync(join(repo, "target/release-source"), {
      recursive: true,
      force: true,
    });
    copyFileSync(
      join(repo, "scripts/package-release-stub.mjs"),
      join(repo, "scripts/package-release.mjs"),
    );
    try {
      const builtWin = success(release(windows, "v1.2.3", "--build-only"));
      assert.match(builtWin, /Built release assets for win32-x64/u);
      assert.ok(existsSync(join(releaseAssets, archive("win32-x64"))));
      assert.ok(existsSync(join(releaseAssets, "install.ps1")));
    } finally {
      copyFileSync(
        join(root, "scripts/package-release.mjs"),
        join(repo, "scripts/package-release.mjs"),
      );
    }
    const published = success(
      release(
        { ...linux, GH_TOKEN: "secret-write-token", GITHUB_TOKEN: "secret-gh" },
        "v1.2.3",
        "--publish-draft",
      ),
    );
    assert.match(published, /Draft release v1\.2\.3 assets were published/u);
    checkTrial();
    checkSums();
    assert.ok(
      !readdirSync(repo).some((file) => file.startsWith("memnive-archives-")),
    );
    assert.equal(readdirSync(draft).length, 7);
    checkSums();
    rmSync(builds);
    for (const host of [linux, {}]) {
      assert.match(success(release(host)), publish);
      checkSums();
      checkTrial();
      assert.ok(!existsSync(builds));
    }

    const outdated = release({ NO_DIGEST: "install.ps1" });
    assert.notEqual(outdated.status, 0);
    assert.match(outdated.stderr, /update gh/u);
    const corrupt = release({ CORRUPT: "install.sh" });
    assert.notEqual(corrupt.status, 0);
    assert.match(corrupt.stderr, /install\.sh/u);
    assert.ok(!existsSync(trial));
  },
);
