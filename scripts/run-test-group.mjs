import { resolveTestFiles, runTests, testEnvironment } from "./test-runner.mjs";

const group = process.argv[2];
const files = resolveTestFiles(group);
const testArgs = process.argv.slice(3);

if (!files) {
  console.error(`unknown test group: ${group}`);
  process.exit(2);
}
if (files.length === 0) {
  console.log(`TAP version 13\n1..0 # ${group} has no tests at this milestone`);
  process.exit(0);
}

const env = testEnvironment(group);
const result = await runTests({ files, testArgs, env });
if (result.error !== undefined) {
  console.error(result.error);
}
process.exitCode = result.status;
