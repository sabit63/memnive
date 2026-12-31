import { resolveTestFiles, runTests, testEnvironment } from "./test-runner.mjs";

const group = process.argv[2];
const files = resolveTestFiles(group);
const testArgs = process.argv.slice(3);

if (!files) {
  console.error(`unknown test group: ${group}`);
  process.exit(2);
}
if (files.length === 0) {
  console.error(`test group ${group} resolved to zero test files`);
  process.exit(1);
}

const env = testEnvironment(group);
const result = await runTests({ files, testArgs, env });
if (result.error !== undefined) {
  console.error(result.error);
}
process.exitCode = result.status;
