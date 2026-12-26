import { lstatSync } from "node:fs";
import { isAbsolute, join, parse } from "node:path";

// A copied process.env loses Windows' case-insensitive key lookup.
export function windowsPowerShell(env = process.env) {
  const keys = Object.keys(env);
  const directory = (name) => {
    const key = keys.find((key) => key.toLowerCase() === name);
    if (!key) return;
    const path = env[key];
    // A lone leading slash on Windows still depends on the current drive.
    if (
      path &&
      isAbsolute(path) &&
      (process.platform !== "win32" || parse(path).root.length > 1)
    )
      return path;
  };
  const programFiles = directory("programfiles");
  if (programFiles) {
    const shell = join(programFiles, "PowerShell");
    const seven = join(shell, "7");
    const executable = join(seven, "pwsh.exe");
    const metadata = (path) => lstatSync(path, { throwIfNoEntry: false });
    if (
      [programFiles, shell, seven].every((path) =>
        metadata(path)?.isDirectory(),
      ) &&
      metadata(executable)?.isFile()
    )
      return { executable, env };
  }
  const systemRoot = directory("systemroot");
  if (!systemRoot)
    throw new Error(
      "An absolute SystemRoot is required for Windows PowerShell.",
    );
  // Point Windows PowerShell 5.1 at its own built-in modules so pwsh's
  // PSModulePath cannot break Get-Acl/Set-Acl and empty USERPROFILE stays safe.
  const v1 = join(systemRoot, "System32", "WindowsPowerShell", "v1.0");
  const clean = { ...env };
  for (const key of keys)
    if (key.toLowerCase() === "psmodulepath") delete clean[key];
  clean.PSModulePath = join(v1, "Modules");
  return {
    executable: join(v1, "powershell.exe"),
    env: clean,
  };
}
