import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { extname, resolve, sep } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const output = resolve(root, ".tmp/room-camera-browser");
const publicRoot = resolve(root, "apps/yichen-desktop-ui/public");
const options = await createBuildOptions(output, {
  production: true,
  splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [
    resolve(
      root,
      "apps/yichen-desktop-ui/tests/fixtures/room-camera-browser.tsx",
    ),
  ],
  outfile: resolve(output, "fixture.js"),
  outdir: undefined,
  write: false,
  minify: false,
});
const files = new Map(
  result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]),
);
const mime = {
  ".css": "text/css",
  ".js": "text/javascript",
  ".json": "application/json",
  ".png": "image/png",
  ".webp": "image/webp",
  ".jpg": "image/jpeg",
  ".svg": "image/svg+xml",
};
const server = createServer(async (request, response) => {
  const pathname = new URL(request.url ?? "/", "http://localhost").pathname;
  const file = files.get(pathname.slice(1));
  if (file) {
    response.setHeader(
      "Content-Type",
      mime[extname(pathname)] ?? "application/octet-stream",
    );
    response.end(file.contents);
  } else if (pathname === "/") {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(
      '<!doctype html><html><head><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}</style><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>',
    );
  } else {
    const target = resolve(publicRoot, `.${pathname}`);
    if (!target.startsWith(`${publicRoot}${sep}`)) {
      response.writeHead(403).end();
      return;
    }
    try {
      const bytes = await readFile(target);
      response.setHeader(
        "Content-Type",
        mime[extname(target)] ?? "application/octet-stream",
      );
      response.end(bytes);
    } catch {
      response.writeHead(404).end();
    }
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const address = server.address();
assert.ok(address && typeof address === "object");
const baseUrl = `http://127.0.0.1:${address.port}`;
const errors = [];
const measurements = [];
let browser;
const settle = (page) =>
  page.evaluate(
    () =>
      new Promise((done) =>
        requestAnimationFrame(() => requestAnimationFrame(done)),
      ),
  );
const measure = (page) =>
  page.evaluate(() => {
    const viewport = document.querySelector(".pixel-scene-world-viewport");
    const map = document.querySelector(".pixel-scene-world-map");
    const person = document.querySelector(
      `[data-actor="${window.roomCameraTest.visitor}"]`,
    );
    if (!viewport || !map || !person)
      throw new Error("actual Scene nodes required");
    const frame = viewport.getBoundingClientRect();
    const cell = person.getBoundingClientRect();
    const sprite = person
      .querySelector(".pixel-scene-person-sprite")
      ?.getBoundingClientRect();
    const scale = new DOMMatrix(getComputedStyle(map).transform).a;
    return {
      width: viewport.clientWidth,
      height: viewport.clientHeight,
      x: cell.left + cell.width / 2 - frame.left,
      y: cell.top + cell.height / 2 - frame.top,
      centreX:
        (viewport.scrollLeft +
          viewport.clientWidth / 2 -
          Number.parseFloat(map.style.left)) /
        scale,
      centreY:
        (viewport.scrollTop +
          viewport.clientHeight / 2 -
          Number.parseFloat(map.style.top)) /
        scale,
      visible: Boolean(
        sprite &&
          sprite.right > frame.left &&
          sprite.left < frame.right &&
          sprite.bottom > frame.top &&
          sprite.top < frame.bottom,
      ),
      actors: [...document.querySelectorAll("[data-actor]")]
        .map((actor) => ({
          id: actor.dataset.actor,
          map: actor.dataset.map,
          cell: actor.dataset.cell,
        }))
        .sort((a, b) => a.id.localeCompare(b.id)),
    };
  });
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  for (const [width, height] of [
    [308, 362],
    [650, 570],
    [970, 720],
  ]) {
    for (const dpi of [1, 1.5, 2]) {
      const context = await browser.newContext({
        viewport: { width, height },
        deviceScaleFactor: dpi,
      });
      const page = await context.newPage();
      page.on("pageerror", (error) => errors.push(error.message));
      await page.goto(baseUrl);
      await page.waitForFunction(() => Boolean(window.roomCameraTest));
      await page.waitForFunction(() => {
        const images = [
          ...document.querySelectorAll(".pixel-scene-person-art img"),
        ];
        return (
          images.length === 4 &&
          images.every((image) => image.complete && image.naturalWidth > 0)
        );
      });
      assert.equal(
        await page.locator('[data-fallback="true"]').count(),
        0,
        "actual source character assets must render",
      );
      await settle(page);
      const initial = await measure(page);
      assert.ok(
        initial.visible,
        `${width}px/${dpi}dpi visitor body must be in frame`,
      );
      assert.ok(
        Math.abs(initial.x - initial.width / 2) < 2,
        "initial camera focuses the actual viewer cell horizontally",
      );
      assert.ok(
        Math.abs(initial.y - initial.height / 2) < 2,
        "initial camera focuses the actual viewer cell vertically",
      );
      measurements.push({
        width,
        height,
        dpi,
        visitor_x: initial.x,
        visitor_y: initial.y,
      });
      if (dpi === 1.5)
        await page.screenshot({
          path: resolve(output, `initial-${width}-${dpi}.png`),
        });
      await page.locator(".pixel-scene-world-viewport").evaluate((element) => {
        element.scrollLeft += 80;
        element.scrollTop += 60;
      });
      const panned = await measure(page);
      await page.evaluate(() => window.roomCameraTest.setZoom(1.2));
      await settle(page);
      const zoomed = await measure(page);
      assert.ok(
        Math.abs(panned.centreX - zoomed.centreX) < 1,
        "normal zoom preserves a user's panned world centre",
      );
      assert.ok(Math.abs(panned.centreY - zoomed.centreY) < 1);
      await page.setViewportSize({
        width: width === 308 ? 650 : 308,
        height: 420,
      });
      await settle(page);
      const resized = await measure(page);
      assert.ok(
        Math.abs(zoomed.centreX - resized.centreX) < 1,
        "resize preserves the real previous centre, not the viewer position",
      );
      assert.ok(Math.abs(zoomed.centreY - resized.centreY) < 1);
      assert.deepEqual(
        resized.actors,
        initial.actors,
        "camera operations cannot change actor IDs, maps or cells",
      );
      await context.close();
    }
  }
  const context = await browser.newContext({
    viewport: { width: 308, height: 362 },
    deviceScaleFactor: 1.5,
  });
  const page = await context.newPage();
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`${baseUrl}/?hidden`);
  await page.waitForFunction(() => Boolean(window.roomCameraTest));
  await settle(page);
  await page.evaluate(() => window.roomCameraTest.reveal());
  await settle(page);
  const revealed = await measure(page);
  assert.ok(revealed.visible);
  assert.ok(
    Math.abs(revealed.x - revealed.width / 2) < 2,
    "a zero-sized initial view cannot seed camera coordinates",
  );
  assert.ok(Math.abs(revealed.y - revealed.height / 2) < 2);
  await context.close();
  assert.deepEqual(errors, []);
  await mkdir(output, { recursive: true });
  console.log(
    `PASS: actual Scene framing in nine narrow/wide/DPI cases, pan/zoom/resize preservation and hidden initial view; actor IDs/maps/cells unchanged. ${JSON.stringify(measurements)}`,
  );
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
