import { resolve } from "node:path";
import { testGroups } from "./test-groups.mjs";
import { repositoryRoot, resolveTestFiles, runTests } from "./test-runner.mjs";

const group = process.argv[2];
const files = resolveTestFiles(group, testGroups);
const testArgs = process.argv.slice(3);

if (!files) {
  console.error(`unknown test group: ${group}`);
  process.exit(2);
}
if (files.length === 0) {
  console.log(`TAP version 13\n1..0 # ${group} has no tests at this milestone`);
  process.exit(0);
}

const env = { ...process.env };
if (["all", "non-dashboard", "runtime", "release"].includes(group)) {
  env.MEMNIVE_RUST_TEST_BINARY ??= resolve(
    repositoryRoot,
    "target/debug",
    process.platform === "win32" ? "memnive.exe" : "memnive",
  );
}
const result = await runTests({ files, testArgs, env });
if (result.error !== undefined) {
  console.error(result.error);
}
process.exitCode = result.status;
