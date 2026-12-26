import { rm } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(fileURLToPath(new URL("..", import.meta.url)));
for (const path of [
  "dist",
  "contracts/dist",
  "packages/dashboard/dist",
  "packages/dashboard/dist-desktop",
]) {
  await rm(resolve(root, path), { force: true, recursive: true });
}
