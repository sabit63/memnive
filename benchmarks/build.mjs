// Count actual IPC sends in a disposable build, without recording arguments.
import { execFileSync } from "node:child_process";
import {
  cpSync,
  readFileSync,
  writeFileSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
} from "node:fs";
import { join, resolve } from "node:path";
const root = resolve(import.meta.dirname, "..");
const target = join(root, "target/context-bench");
mkdirSync(target, { recursive: true });
const copy = mkdtempSync(join(target, "src-"));
try {
  for (const name of [
    "Cargo.toml",
    "Cargo.lock",
    "crates",
    "contracts/generated",
  ])
    cpSync(join(root, name), join(copy, name), { recursive: true });
  const recall = process.argv.includes("--mcp-recall");
  if (recall)
    cpSync(
      join(import.meta.dirname, "mcp-recall/seed.rs"),
      join(copy, "crates/memnive/examples/mcp-recall-graph.rs"),
    );
  const file = join(copy, "crates/memnive/src/ipc/client.rs");
  const source = readFileSync(file, "utf8");
  const write = "stream.write_all(&frame).await?;";
  if (source.split(write).length !== 2) throw Error("Check Worker send site");
  writeFileSync(
    file,
    source.replace(
      write,
      write +
        `
        if let Some(path) = std::env::var_os("BENCH_WORKER_METHODS") {
            use std::io::Write;
            let mut output = std::fs::OpenOptions::new().append(true).open(path)?;
            writeln!(output, "{method}")?;
        }`,
    ),
  );
  execFileSync(
    "cargo",
    [
      "build",
      "--locked",
      "--offline",
      "-p",
      "memnive",
      "--all-features",
      "--bin",
      "memnive",
      ...(recall ? ["--example", "mcp-recall-graph"] : []),
      "--target-dir",
      target,
    ],
    {
      cwd: copy,
      stdio: "inherit",
      env: {
        ...process.env,
        MEMNIVE_DASHBOARD_ASSETS_DIR: join(root, "packages/dashboard/dist"),
      },
    },
  );
} finally {
  rmSync(copy, { recursive: true, force: true });
}
