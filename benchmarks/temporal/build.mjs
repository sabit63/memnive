import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..", "..");
const target = join(root, "target", "temporal-bench");
mkdirSync(target, { recursive: true });
const copy = mkdtempSync(join(target, "temporal-"));
try {
  for (const name of [
    "Cargo.toml",
    "Cargo.lock",
    "crates",
    join("contracts", "generated"),
  ])
    cpSync(join(root, name), join(copy, name), { recursive: true });
  cpSync(
    join(import.meta.dirname, "seed.rs"),
    join(copy, "crates", "memnive", "examples", "temporal.rs"),
  );
  const cargo = (...args) =>
    execFileSync("cargo", args, {
      cwd: copy,
      stdio: "inherit",
      timeout: 600000,
    });
  const args = [
    "--offline",
    "--locked",
    "-p",
    "memnive",
    "--features",
    "cli",
    "--target-dir",
    target,
    "--example",
    "temporal",
  ];
  cargo("fmt", "-p", "memnive", "--check");
  cargo("clippy", ...args, "--", "-D", "warnings");
  cargo("build", ...args, "--bin", "memnive");
} finally {
  rmSync(copy, { recursive: true, force: true });
}
