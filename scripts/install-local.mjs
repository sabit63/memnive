// Build this checkout and install it through the release installer, so both go
// to the same place. The arguments are passed on to that installer.
import { execFileSync } from "node:child_process";
import { mkdirSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { buildNativeBinaries } from "./native-build.mjs";
import { packageArchive, writeInstallers } from "./package-release.mjs";
import { windowsPowerShell } from "./windows-powershell.mjs";

const windows = process.platform === "win32";
process.chdir(resolve(import.meta.dirname, ".."));
const output = resolve("target/local-assets");
const clean = () =>
  rmSync(output, { recursive: true, force: true, maxRetries: 3 });

clean();
try {
  // Only the installer writes its result to stdout.
  const { binary, desktop } = buildNativeBinaries({ stdio: ["inherit", 2, 2] });
  mkdirSync(output, { recursive: true });
  packageArchive({ binary, desktop, output, preview: true });
  writeInstallers({ output, repository: "sabit63/memnive", preview: true });
  const version = execFileSync(binary, ["--version"], {
    encoding: "utf8",
  }).trim();
  const { executable, env } = windows
    ? windowsPowerShell()
    : { executable: "sh", env: process.env };
  const args = windows
    ? [
        "-NoLogo",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        join(output, "install.ps1"),
        "-Version",
        version,
        "-ReleaseDirectory",
        output,
        "-LocalCheckout",
        process.cwd(),
      ]
    : [
        join(output, "install.sh"),
        "--version",
        version,
        "--release-directory",
        output,
        "--local-checkout",
        process.cwd(),
      ];
  execFileSync(executable, [...args, ...process.argv.slice(2)], {
    env,
    stdio: "inherit",
  });
} catch (error) {
  // The failed command has already reported its own error.
  if (typeof error.status !== "number") throw error;
  process.exitCode = error.status;
} finally {
  clean();
}
