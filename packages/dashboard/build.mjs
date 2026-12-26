import { createHash } from "node:crypto";
import { mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { build as buildJavaScript } from "esbuild";

const dashboardRoot = dirname(fileURLToPath(import.meta.url));
const repositoryRoot = resolve(dashboardRoot, "../..");
const defaultThemePath = join(dashboardRoot, "theme.json");
const defaultOutputDirectory = join(dashboardRoot, "dist");
const defaultStylesPath = join(dashboardRoot, "src/dashboard.css");
const expectedThemeSchema = "morphous.theme.v1";
const requiredPaletteRoles = new Set([
  "Background",
  "Ink",
  "Primary",
  "Secondary",
  "Accent",
  "Signal",
  "Surface",
  "Muted",
  "Depth",
]);
const cssTokenName = /^[a-z][a-z0-9-]*$/u;
const hexColor = /^#[0-9a-f]{6}$/iu;
const oklchValue = /^oklch\([^()]+\)$/u;

if (isMainModule()) {
  buildDashboardAssets(parseArguments(process.argv.slice(2))).catch((error) => {
    process.stderr.write(
      `dashboard asset build failed: ${error instanceof Error ? error.message : String(error)}\n`,
    );
    process.exitCode = 1;
  });
}

export async function buildDashboardAssets({
  outputDirectory = defaultOutputDirectory,
  themePath = defaultThemePath,
  stylesPath = defaultStylesPath,
  desktop = false,
} = {}) {
  const theme = JSON.parse(await readFile(themePath, "utf8"));
  validateTheme(theme);

  const layoutCss = await readFile(stylesPath, "utf8");
  const css = `${themeToCss(theme)}\n${layoutCss}`;
  const javascript = await bundleDashboardJavascript(desktop);
  const icon = await readFile(
    join(repositoryRoot, "crates/memnive-desktop/icons/icon.png"),
  );
  const cssHash = sha256(css);
  const javascriptHash = sha256(javascript);
  const assetsDirectory = join(outputDirectory, "assets");
  const cssFile = `dashboard.${cssHash.slice(0, 16)}.css`;
  const javascriptFile = `dashboard.${javascriptHash.slice(0, 16)}.js`;
  const manifest = {
    schemaVersion: 1,
    theme: {
      schema: theme.schema,
      slug: theme.identity.slug,
      name: theme.identity.name,
    },
    assets: {
      css: assetRecord(cssFile, css),
      javascript: assetRecord(javascriptFile, javascript),
      icon: assetRecord("icon.png", icon),
    },
  };
  const manifestText = `${JSON.stringify(manifest, null, 2)}\n`;

  const assets = new Map([
    [cssFile, css],
    [javascriptFile, javascript],
    ["icon.png", icon],
    ["manifest.json", manifestText],
  ]);
  await mkdir(assetsDirectory, { recursive: true });
  for (const name of await readdir(assetsDirectory))
    if (!assets.has(name))
      await rm(join(assetsDirectory, name), { force: true, recursive: true });
  for (const [name, content] of assets)
    await writeIfChanged(join(assetsDirectory, name), content);
  await writeIfChanged(
    join(outputDirectory, "index.html"),
    dashboardHtml(theme, cssFile, javascriptFile),
  );

  return {
    outputDirectory,
    cssFile,
    javascriptFile,
    manifestFile: "manifest.json",
  };
}

export function validateTheme(theme) {
  if (!isRecord(theme) || theme.schema !== expectedThemeSchema) {
    throw new Error(`theme schema must be ${expectedThemeSchema}`);
  }
  if (!isRecord(theme.identity) || !nonEmptyString(theme.identity.slug)) {
    throw new Error("theme identity.slug is required");
  }
  if (!nonEmptyString(theme.identity.name)) {
    throw new Error("theme identity.name is required");
  }
  if (!Array.isArray(theme.palette) || theme.palette.length === 0) {
    throw new Error("theme palette must be a non-empty array");
  }

  const paletteRoles = new Set();
  for (const color of theme.palette) {
    if (
      !isRecord(color) ||
      !nonEmptyString(color.role) ||
      !nonEmptyString(color.name) ||
      !hexColor.test(color.hex) ||
      !nonEmptyString(color.oklch) ||
      !oklchValue.test(color.oklch)
    ) {
      throw new Error(
        "theme palette entries must contain valid role, hex, and oklch values",
      );
    }
    if (paletteRoles.has(color.role)) {
      throw new Error(`theme palette role is duplicated: ${color.role}`);
    }
    paletteRoles.add(color.role);
  }
  for (const role of requiredPaletteRoles) {
    if (!paletteRoles.has(role)) {
      throw new Error(`theme palette role is missing: ${role}`);
    }
  }

  if (!isRecord(theme.light) || !isRecord(theme.dark)) {
    throw new Error("theme must contain light and dark token maps");
  }
  const lightKeys = Object.keys(theme.light).sort();
  const darkKeys = Object.keys(theme.dark).sort();
  if (JSON.stringify(lightKeys) !== JSON.stringify(darkKeys)) {
    throw new Error("light and dark token keys must match");
  }
  if (theme.light.radius !== "0.5rem" || theme.dark.radius !== "0.5rem") {
    throw new Error("light and dark radius tokens must be 0.5rem");
  }
  for (const key of lightKeys) {
    if (!cssTokenName.test(key)) {
      throw new Error(`invalid CSS token name: ${key}`);
    }
    if (
      !validTokenValue(theme.light[key]) ||
      !validTokenValue(theme.dark[key])
    ) {
      throw new Error(`invalid light/dark token value: ${key}`);
    }
  }
  if (
    !nonEmptyString(theme.typography) ||
    !theme.typography.includes("Geist") ||
    !theme.typography.includes("Noto Sans JP")
  ) {
    throw new Error("theme typography must document Geist and Noto Sans JP");
  }
  if (!nonEmptyString(theme.layout) || !theme.layout.includes("8px")) {
    throw new Error("theme layout must document the 8px grid");
  }
  return theme;
}

function themeToCss(theme) {
  const light = cssTokens(theme.light);
  const dark = cssTokens(theme.dark);
  return `:root {\n  color-scheme: light;\n${light}  --font-sans: Geist, "Noto Sans JP", ui-sans-serif, system-ui, sans-serif;\n  --grid-unit: 8px;\n}\n\n[data-theme="dark"] {\n  color-scheme: dark;\n${dark}}\n\n@media (prefers-color-scheme: dark) {\n  :root:not([data-theme="light"]) {\n    color-scheme: dark;\n${dark}  }\n}\n`;
}

function cssTokens(tokens) {
  return Object.entries(tokens)
    .map(([key, value]) => `  --${key}: ${value};\n`)
    .join("");
}

function dashboardHtml(theme, cssFile, javascriptFile) {
  const title = "MEMNIVE Dashboard";
  const themeColor = theme.palette.find((color) => color.role === "Depth").hex;
  return `<!doctype html>
<html lang="en" data-theme="dark">
  <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <meta name="theme-color" content="${themeColor}">
    <meta name="dashboard-assets-manifest" content="assets/manifest.json">
    <title>${title}</title>
    <link rel="icon" type="image/png" href="assets/icon.png">
    <link rel="stylesheet" href="assets/${cssFile}">
  </head>
  <body>
    <div id="app"></div>
    <script type="module" src="assets/${javascriptFile}"></script>
  </body>
</html>
`;
}

async function bundleDashboardJavascript(desktop) {
  const result = await buildJavaScript({
    bundle: true,
    define: { "process.env.NODE_ENV": '"production"' },
    entryPoints: [
      join(dashboardRoot, desktop ? "src/desktop-main.tsx" : "src/main.tsx"),
    ],
    format: "esm",
    logLevel: "silent",
    minify: true,
    platform: "browser",
    sourcemap: false,
    splitting: false,
    target: "es2022",
    write: false,
  });
  const output = result.outputFiles[0];
  if (output === undefined) throw new Error("dashboard bundle is empty");
  return output.contents;
}

// Cargo rebuilds the crates that embed these files when a file's modification
// time changes, even if its content is the same.
async function writeIfChanged(path, content) {
  const bytes = Buffer.from(content);
  const current = await readFile(path).catch(() => undefined);
  if (!current?.equals(bytes)) await writeFile(path, bytes);
}

function assetRecord(file, content) {
  const bytes = Buffer.isBuffer(content) ? content : Buffer.from(content);
  return {
    file,
    bytes: bytes.byteLength,
    sha256: sha256(bytes),
  };
}

function parseArguments(argv) {
  const options = {};
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === "--desktop") {
      options.desktop = true;
      options.outputDirectory ??= join(dashboardRoot, "dist-desktop");
      continue;
    }
    if (argument === "--theme" || argument === "--output") {
      const value = argv[index + 1];
      if (value === undefined || value.startsWith("--")) {
        throw new Error(`${argument} requires a path`);
      }
      options[argument === "--theme" ? "themePath" : "outputDirectory"] =
        resolve(repositoryRoot, value);
      index += 1;
    } else {
      throw new Error(`unknown argument: ${argument}`);
    }
  }
  return options;
}

function validTokenValue(value) {
  return (
    nonEmptyString(value) && (oklchValue.test(value) || value === "0.5rem")
  );
}

function isRecord(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function nonEmptyString(value) {
  return typeof value === "string" && value.trim().length > 0;
}

function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}

function isMainModule() {
  return (
    process.argv[1] !== undefined &&
    resolve(process.argv[1]) === fileURLToPath(import.meta.url)
  );
}
