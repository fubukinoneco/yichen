import { copyFile, mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

import { build } from "esbuild";

import { publicAssetUrlPlugin } from "../frontend/config.mjs";

const root = resolve(import.meta.dirname, "../..");
const output = resolve(root, "artifacts/b042-visual");
await mkdir(output, { recursive: true });
await mkdir(resolve(output, "assets"), { recursive: true });
await copyFile(
  resolve(
    root,
    "apps/yichen-desktop-ui/public/brand/celestial-shell-background.png",
  ),
  resolve(output, "assets/celestial-shell-background.png"),
);
await build({
  absWorkingDir: root,
  entryPoints: ["tools/verify/b042-visual-entry.tsx"],
  bundle: true,
  jsx: "automatic",
  format: "esm",
  outdir: output,
  entryNames: "scene",
  assetNames: "assets/[name]-[hash]",
  loader: { ".png": "file", ".jpg": "file", ".jpeg": "file" },
  plugins: [publicAssetUrlPlugin()],
  logLevel: "info",
});
await writeFile(
  resolve(output, "index.html"),
  '<!doctype html><html lang="zh-CN"><head><meta charset="UTF-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>易辰 B042 验收</title><link rel="stylesheet" href="./scene.css"></head><body><div id="root"></div><script type="module" src="./scene.js"></script></body></html>',
  "utf8",
);
