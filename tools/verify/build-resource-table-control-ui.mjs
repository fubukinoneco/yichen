import { mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

import { build } from "esbuild";

import { publicAssetUrlPlugin } from "../frontend/config.mjs";

const root = resolve(import.meta.dirname, "../..");
const output = resolve(
  root,
  "artifacts/test_runs/resource-table-control-ui-20260906",
);

await mkdir(output, { recursive: true });
await build({
  absWorkingDir: root,
  entryPoints: ["tools/verify/resource-table-control-ui-entry.tsx"],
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
  '<!doctype html><html lang="zh-CN"><head><meta charset="UTF-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>资源表控制 UI 纯 Mock 验证</title><link rel="stylesheet" href="./scene.css"></head><body><div id="root"></div><script type="module" src="./scene.js"></script></body></html>',
  "utf8",
);
