import { build } from "vite";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const extRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const outDir = path.join(extRoot, "dist");

fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });

// 1. Content script: self-contained IIFE bundle (MV3 classic content script).
await build({
  root: extRoot,
  configFile: false,
  logLevel: "warn",
  publicDir: false,
  build: {
    outDir,
    emptyOutDir: false,
    target: "chrome105",
    minify: "esbuild",
    lib: {
      entry: path.join(extRoot, "src/content/index.ts"),
      name: "ChatQuarryContent",
      formats: ["iife"],
      fileName: () => "content.js",
    },
  },
});

// 2. Service worker: MV3 ES module bundle.
await build({
  root: extRoot,
  configFile: false,
  logLevel: "warn",
  publicDir: false,
  build: {
    outDir,
    emptyOutDir: false,
    target: "chrome105",
    minify: "esbuild",
    lib: {
      entry: path.join(extRoot, "src/background/service_worker.ts"),
      formats: ["es"],
      fileName: () => "service_worker.js",
    },
  },
});

// 3. Popup script: MV3 ES module bundle.
await build({
  root: extRoot,
  configFile: false,
  logLevel: "warn",
  publicDir: false,
  build: {
    outDir,
    emptyOutDir: false,
    target: "chrome105",
    minify: "esbuild",
    lib: {
      entry: path.join(extRoot, "src/popup/popup.ts"),
      formats: ["es"],
      fileName: () => "popup.js",
    },
  },
});

// 4. Copy static MV3 manifest and popup HTML/CSS verbatim.
fs.copyFileSync(path.join(extRoot, "public/manifest.json"), path.join(outDir, "manifest.json"));
fs.copyFileSync(path.join(extRoot, "src/popup/popup.html"), path.join(outDir, "popup.html"));
fs.copyFileSync(path.join(extRoot, "src/popup/popup.css"), path.join(outDir, "popup.css"));

console.log(`Built MV3 extension into ${outDir}`);
