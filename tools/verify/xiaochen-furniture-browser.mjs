import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { extname, resolve, sep } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const output = resolve(root, ".tmp/xiaochen-furniture-browser");
const publicRoot = resolve(root, "apps/yichen-desktop-ui/public");
await mkdir(output, { recursive: true });
const options = await createBuildOptions(output, { production: true, splitting: false });
const result = await build({ ...options, entryPoints: [resolve(root, "apps/yichen-desktop-ui/tests/fixtures/xiaochen-furniture-browser.tsx")],
  outfile: resolve(output, "fixture.js"), outdir: undefined, write: false, minify: false });
const files = new Map(result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]));
const mime = { ".css": "text/css", ".js": "text/javascript", ".png": "image/png", ".json": "application/json" };
const server = createServer(async (request, response) => {
  const path = new URL(request.url ?? "/", "http://localhost").pathname;
  const file = files.get(path.slice(1));
  if (file) { response.setHeader("Content-Type", mime[extname(path)] ?? "application/octet-stream"); response.end(file.contents); return; }
  if (path === "/") { response.setHeader("Content-Type", "text/html; charset=utf-8"); response.end('<!doctype html><html><head><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}</style><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>'); return; }
  const target = resolve(publicRoot, `.${path}`);
  if (!target.startsWith(`${publicRoot}${sep}`)) { response.writeHead(403).end(); return; }
  try { response.setHeader("Content-Type", mime[extname(target)] ?? "application/octet-stream"); response.end(await readFile(target)); }
  catch { response.writeHead(404).end(); }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
try {
  browser = await chromium.launch({ headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH ? { executablePath: process.env.YICHEN_CHROMIUM_PATH } : {}) });
  const page = await browser.newPage({ viewport: { width: 1200, height: 950 }, deviceScaleFactor: 1.5 });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  await page.waitForFunction(() => {
    const imgs = [...document.querySelectorAll(".pixel-scene-person-art img")];
    return imgs.length === 12 && imgs.every((img) => img.complete && img.naturalWidth === 128);
  });
  assert.equal(await page.locator('[data-fallback="true"]').count(), 0);
  const poses = await page.locator("[data-actor]").evaluateAll((nodes) => nodes.map((node) => ({
    id: node.dataset.actor, direction: node.dataset.direction, pose: node.dataset.pose,
    usePoint: node.dataset.usePointId, furniture: node.dataset.usingFurnitureId,
    artDepth: getComputedStyle(node.querySelector(".pixel-scene-person-art")).zIndex,
    cell: node.dataset.cell,
    artRect: JSON.stringify(node.querySelector(".pixel-scene-person-art").getBoundingClientRect().toJSON()),
    furnitureRect: JSON.stringify(document.querySelector(`[data-furniture="${node.dataset.usingFurnitureId}"] .pixel-scene-furniture-art`)?.getBoundingClientRect().toJSON()),
    furnitureDepth: [...document.querySelectorAll("[data-furniture]")].filter((item) => item.dataset.furniture === node.dataset.usingFurnitureId)
      .map((item) => [...item.querySelectorAll("*")].filter((child) => child.style.zIndex).map((child) => ({ className: child.className, zIndex: child.style.zIndex }))),
  })));
  assert.equal(poses.length, 12);
  assert.ok(poses.every((pose) => pose.usePoint === "use-1" && pose.furniture === `f-${pose.id}`));
  assert.deepEqual(errors, []);
  await page.screenshot({ path: resolve(output, "chair-and-four-bed-directions.png") });
  await writeFile(resolve(output, "report.json"), JSON.stringify({ structural_render: "passed", visual_approval: "pending", poses }, null, 2));
  console.log(`PASS: 12 actual Scene furniture-linked sprites; visual alignment pending review. ${output}`);
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
