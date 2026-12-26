import { execFileSync } from "node:child_process";
// Fixed identity, timestamps and tree. Never run Git in the real checkout.
export function git(cwd, ...args) {
  const env = {
    PATH: process.env.PATH,
    HOME: cwd,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_AUTHOR_DATE: "2025-02-01T10:00:00Z",
    GIT_COMMITTER_DATE: "2025-02-01T10:00:00Z",
  };
  return execFileSync(
    "git",
    [
      "-c",
      "user.name=Fixture",
      "-c",
      "user.email=fixture@example.invalid",
      "-c",
      "core.hooksPath=/dev/null",
      ...args,
    ],
    { cwd, env, encoding: "utf8" },
  );
}
