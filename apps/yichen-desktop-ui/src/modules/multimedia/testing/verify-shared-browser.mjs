import assert from "node:assert/strict";
import { build } from "esbuild";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../../../../..");
const label = process.argv.find(value => value.startsWith("--label="))?.slice(8) ?? "browser-a01";
const presentationOnly = process.argv.includes("--presentation-only");
if (!/^[a-z0-9-]+$/.test(label)) throw new Error("invalid label");
const output = resolve(root, `.validation/multimedia-shared-20261026/${label}`); await mkdir(output, { recursive: true });
const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
const bundle = await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/src/modules/multimedia/testing/shared-browser-entry.tsx"], outfile: resolve(output, "fixture.js"),
  bundle: true, write: false, format: "esm", jsx: "automatic", target: "es2022", logLevel: "warning" });
const files = new Map(bundle.outputFiles.map(file => [file.path.split(/[\\/]/).at(-1), file.contents]));
const server = createServer(async (request, response) => {
  try {
    if (request.url === "/") { response.setHeader("Content-Type", "text/html; charset=utf-8"); response.end('<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}</style><div id="root"></div><script type="module" src="/fixture.js"></script>'); return; }
    const name = request.url?.slice(1);
    if (files.has(name)) { response.setHeader("Content-Type", name.endsWith("css") ? "text/css" : "text/javascript"); response.end(files.get(name)); return; }
    if (["/assets/audio.wav", "/assets/landscape.mp4"].includes(request.url)) {
      response.setHeader("Content-Type", request.url.endsWith("wav") ? "audio/wav" : "video/mp4");
      response.end(await readFile(resolve(root, "apps/yichen-desktop-ui/tests/fixtures/multimedia", request.url.split("/").at(-1)))); return;
    }
    response.writeHead(404); response.end();
  } catch { response.writeHead(500); response.end(); }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const evidence = { startedAt: new Date().toISOString(), node: process.version,
  scope: presentationOnly ? "presentation-and-five-instance-controls; decoder/PiP evidence retained in browser-a02" : "shared-media-full",
  boundary: "Real isolated Chrome decoder and browser PiP API; injected resource/acceptance/details ports, not native Yichen, WebView2, platform-account or OS-key end-to-end evidence", cases: [], errors: [] };
let browser;
try {
  browser = await chromium.launch({ headless: true,
    ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}), args: ["--autoplay-policy=no-user-gesture-required"] });
  const page = await browser.newPage({ viewport: { width: 1366, height: 900 } });
  page.on("pageerror", error => evidence.errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}`, { waitUntil: "load" }); await page.evaluate(() => window.sharedMediaVerification.ready);
  await page.evaluate(async () => { const api = window.sharedMediaVerification; await api.play("a"); window.originalSharedMediaElement = api.players.get(api.initialId).element; });
  await page.waitForFunction(() => window.originalSharedMediaElement.currentTime > 0.25);
  if (!presentationOnly) {
  const prepared = await page.evaluate(async () => {
    const api = window.sharedMediaVerification, element = window.originalSharedMediaElement;
    api.defer("offline"); const operation = api.play("offline").catch(error => error.message);
    const before = element.currentTime; await new Promise(done => setTimeout(done, 200));
    const during = element.currentTime, loads = api.metrics().players[0].loads.length;
    api.release("offline"); const error = await operation;
    return { before, during, loads, error, same: api.players.get(api.initialId).element === element, current: api.runtime.module.snapshot().instances[0].current.title };
  });
  assert.ok(prepared.during > prepared.before); assert.equal(prepared.loads, 1); assert.equal(prepared.same, true); assert.match(prepared.current, / a$/);
  evidence.cases.push({ name: "prepare-failure-keeps-old-decoder-running", ...prepared });
  for (const [name, fault] of [["bad", null], ["b", "reject"], ["c", "unknown"]]) {
    const restored = await page.evaluate(async ({ name, fault }) => {
      const api = window.sharedMediaVerification, element = window.originalSharedMediaElement;
      api.runtime.module.seek(api.initialId, 1); api.error(name, fault);
      const start = performance.now(), before = element.currentTime;
      const error = await api.play(name).then(() => null, error => error.message);
      const instance = api.runtime.module.snapshot().instances[0];
      return { error, before, after: element.currentTime, interruptionMs: performance.now() - start, same: api.players.get(api.initialId).element === element,
        current: instance.current.title, status: instance.media.status, message: instance.message, leases: api.metrics().leases };
    }, { name, fault });
    assert.equal(restored.same, true); assert.match(restored.current, / a$/); assert.equal(restored.status, "playing");
    assert.ok(Math.abs(restored.after - restored.before) < 0.35); assert.equal(restored.leases, 1); assert.ok(restored.error);
    if (fault === "unknown") assert.match(restored.message, /接受结果未知/);
    evidence.cases.push({ name: `${name}-cut-source-same-element-rollback`, ...restored });
  }
  await page.evaluate(() => window.sharedMediaVerification.play("video"));
  await page.waitForFunction(() => window.originalSharedMediaElement.videoWidth > 0 && window.originalSharedMediaElement.readyState >= 3);
  await page.evaluate(() => new Promise((done, reject) => {
    const timer = setTimeout(() => reject(new Error("real_video_frame_timeout")), 2000);
    window.originalSharedMediaElement.requestVideoFrameCallback(() => { clearTimeout(timer); done(); });
  }));
  const videoPixels = await page.evaluate(() => {
    const video = window.originalSharedMediaElement, canvas = document.createElement("canvas"); canvas.width = 64; canvas.height = 36;
    const context = canvas.getContext("2d"); context.drawImage(video, 0, 0, 64, 36);
    return { width: video.videoWidth, height: video.videoHeight, colors: new Set(Array.from(context.getImageData(0, 0, 64, 36).data).filter((_, index) => index % 4 !== 3)).size };
  });
  evidence.cases.push({ name: "original-video-decodes-real-nonblank-frames", ...videoPixels });
  await page.screenshot({ path: resolve(output, "desktop-video.png"), fullPage: true });
  assert.ok(videoPixels.colors > 10);
  const pipBefore = await page.evaluate(() => window.sharedMediaVerification.runtime.module.snapshot().instances[0].media.pictureInPicture);
  if (pipBefore.eligible) {
    await page.getByRole("button", { name: "画中画", exact: true }).click();
    const pip = await page.evaluate(() => ({ active: document.pictureInPictureElement === window.originalSharedMediaElement,
      state: window.sharedMediaVerification.runtime.module.snapshot().instances[0].media.pictureInPicture, elements: document.querySelectorAll("video").length }));
    assert.equal(pip.elements, 1);
    if (pip.active) {
      await page.evaluate(() => window.sharedMediaVerification.render("audio"));
      assert.equal(await page.evaluate(() => document.pictureInPictureElement === window.originalSharedMediaElement), true);
      await page.evaluate(() => window.sharedMediaVerification.play("a"));
      assert.equal(await page.evaluate(() => document.pictureInPictureElement === null), true);
    } else assert.ok(pip.state.error, "browser refusal must be visible and must not create a second element");
    evidence.cases.push({ name: "real-browser-pip-request-and-view-or-source-transition", ...pip });
  } else evidence.cases.push({ name: "real-browser-pip-capability", result: "unavailable in this Chrome runtime", state: pipBefore });
  }
  await page.evaluate(() => window.sharedMediaVerification.render("page"));
  await page.getByRole("tab", { name: "评论", exact: true }).click(); await page.getByText("引用材料完整标题", { exact: true }).waitFor();
  assert.equal(await page.locator(".mm-comment-materials article").count(), 2); assert.equal(await page.locator(".mm-comment-materials textarea,.mm-comment-materials input").count(), 0);
  await page.screenshot({ path: resolve(output, "desktop-comments.png"), fullPage: true });
  evidence.cases.push({ name: "read-only-horizontal-comment-materials", materials: 2 });
  for (const [mode, width, height] of [["page", 390, 700], ["audio", 360, 160]]) {
    await page.setViewportSize({ width, height }); await page.evaluate(mode => window.sharedMediaVerification.render(mode), mode);
    if (mode === "page") await page.getByRole("tab", { name: "播放器控制", exact: true }).click();
    await page.getByRole("button", { name: "更多资源信息", exact: true }).click();
    await page.getByRole("region", { name: "正式资源资料", exact: true }).waitFor();
    const layout = await page.evaluate(() => ({ fits: document.documentElement.scrollWidth <= innerWidth + 1 && document.documentElement.scrollHeight <= innerHeight + 1,
      listFits: document.querySelector(".mm-resource-details .mm-browser-list").scrollWidth <= document.querySelector(".mm-resource-details .mm-browser-list").clientWidth + 1,
      same: window.sharedMediaVerification.players.get(window.sharedMediaVerification.initialId).element === window.originalSharedMediaElement,
      sourceRevision: window.sharedMediaVerification.runtime.module.snapshot().instances[0].current.revision }));
    assert.equal(layout.fits, true); assert.equal(layout.listFits, true); assert.equal(layout.same, true);
    await page.screenshot({ path: resolve(output, `${mode}-details.png`), fullPage: true });
    await page.getByRole("button", { name: "返回播放器", exact: true }).click();
    evidence.cases.push({ name: `${mode}-details-layout-and-same-player-return`, ...layout });
  }
  const ownership = await page.evaluate(async () => {
    const api = window.sharedMediaVerification;
    const ids = [api.initialId, ...Array.from({ length: 4 }, () => api.runtime.module.createInstance())];
    for (const id of ids) await api.play("a", id);
    api.runtime.module.seek(ids[1], 0.3); api.runtime.module.selectInstance(ids[0]); api.render("page");
    const ownerAfterView = api.system.snapshot().ownerId;
    api.runtime.module.seek(ids[3], 0.5); api.handlers.get("pause")({ action: "pause" });
    await Promise.resolve();
    const states = api.runtime.module.snapshot().instances.map(instance => ({ id: instance.id, status: instance.media.status }));
    const result = { ids, ownerAfterView, ownerAfterSystem: api.system.snapshot().ownerId, states, cap: api.runtime.module.createInstance(), metrics: api.metrics() };
    return result;
  });
  assert.equal(ownership.ownerAfterView, ownership.ids[1]); assert.equal(ownership.ownerAfterSystem, ownership.ids[3]); assert.equal(ownership.cap, null);
  assert.equal(ownership.states.filter(instance => instance.status === "paused").length, 1); assert.equal(ownership.states.filter(instance => instance.status === "playing").length, 4);
  evidence.cases.push({ name: "five-real-decoders-single-system-owner-without-peer-pause", ...ownership });
  const cleanup = await page.evaluate(() => window.sharedMediaVerification.dispose());
  assert.deepEqual(cleanup, { leases: 0, players: 0 }); assert.deepEqual(evidence.errors, []); evidence.cases.push({ name: "identity-disposal-clears-owners-and-leases", ...cleanup });
  evidence.passed = true;
} catch (error) { evidence.passed = false; evidence.failure = error.stack ?? String(error); process.exitCode = 1; }
finally { await browser?.close(); await new Promise(done => server.close(done)); await writeFile(resolve(output, "results.json"), JSON.stringify(evidence, null, 2) + "\n"); }
process.stdout.write(JSON.stringify(evidence, null, 2) + "\n");
