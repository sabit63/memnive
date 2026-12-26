import { execFileSync, execSync } from "node:child_process";
import { join } from "node:path";

// The local installer and the tagged release build the same pair of binaries.
export function buildNativeBinaries({ cwd, cargoTarget, stdio = "inherit" }) {
  // pnpm is a .cmd file on Windows.
  execSync("pnpm install --frozen-lockfile", { cwd, stdio });
  execSync("pnpm run build:desktop", { cwd, stdio });

  function build(name, ...options) {
    const flags = ["build", "--locked", "--release"];
    const target = ["-p", name, ...options];
    if (cargoTarget) {
      // Keep release artifacts separate from ordinary builds of the checkout.
      execFileSync("cargo", [...flags, ...target], {
        cwd,
        stdio,
        env: { ...process.env, CARGO_TARGET_DIR: cargoTarget },
      });
      const file = process.platform === "win32" ? `${name}.exe` : name;
      return join(cargoTarget, "release", file);
    }

    // A local build respects Cargo's configured target directory.
    return execFileSync(
      "cargo",
      [...flags, "--message-format=json-render-diagnostics", ...target],
      {
        cwd,
        encoding: "utf8",
        maxBuffer: 64 * 1024 * 1024,
        stdio: ["inherit", "pipe", 2],
      },
    )
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line))
      .findLast((message) => message.executable).executable;
  }

  return {
    binary: build(
      "memnive",
      "--features",
      "cli,dashboard-http,mcp-http",
      "--bin",
      "memnive",
    ),
    desktop: build("memnive-desktop"),
  };
}
