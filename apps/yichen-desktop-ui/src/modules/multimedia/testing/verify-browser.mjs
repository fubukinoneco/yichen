import assert from "node:assert/strict";
import { build } from "esbuild";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../../../../..");
const lyricsOnly = process.argv.includes("--lyrics-only");
const enhancementsOnly = process.argv.includes("--enhancements-only");
const output = resolve(root, `.validation/multimedia-mainline-20261026/${enhancementsOnly ? "browser-enhancements-a01" : lyricsOnly ? "browser-lyrics-a01" : "browser"}`);
await mkdir(output, { recursive: true });
const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const bundle = await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/tests/browser/multimedia-entry.tsx"],
  outfile: resolve(output, "fixture.js"), bundle: true, write: false, format: "esm", jsx: "automatic", target: "es2022", logLevel: "warning" });
const files = new Map(bundle.outputFiles.map(file => [file.path.split(/[\\/]/).at(-1), file.contents]));
const server = createServer(async (request, response) => {
  try {
    if (request.url === "/") {
      response.setHeader("Content-Type", "text/html; charset=utf-8");
      response.end('<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}</style><div id="root"></div><script type="module" src="/fixture.js"></script>');
      return;
    }
    const name = request.url?.slice(1);
    if (files.has(name)) {
      response.setHeader("Content-Type", name.endsWith(".css") ? "text/css" : "text/javascript");
      response.end(files.get(name)); return;
    }
    if (["/assets/audio.wav", "/assets/landscape.mp4"].includes(request.url)) {
      response.setHeader("Content-Type", request.url.endsWith("wav") ? "audio/wav" : "video/mp4");
      response.end(await readFile(resolve(root, "apps/yichen-desktop-ui/tests/fixtures/multimedia", request.url.split("/").at(-1))));
      return;
    }
    response.writeHead(404); response.end();
  } catch { response.writeHead(500); response.end(); }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const errors = [];
const evidence = { startedAt: new Date().toISOString(), node: process.version, runtime: "real Chrome decoder; isolated module resource/persistence ports, not native resource-use E2E", cases: [], errors };
let browser;
try {
  browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_CHROMIUM_PATH,
    args: ["--autoplay-policy=no-user-gesture-required"] });
  const page = await browser.newPage({ viewport: { width: 1366, height: 900 } });
  page.on("pageerror", error => errors.push(error.message));
  await page.addInitScript(() => {
    const pending = new Map();
    const request = window.requestAnimationFrame.bind(window), cancel = window.cancelAnimationFrame.bind(window);
    window.requestAnimationFrame = callback => {
      const id = request(time => { pending.delete(id); callback(time); });
      pending.set(id, true); return id;
    };
    window.cancelAnimationFrame = id => { pending.delete(id); cancel(id); };
    window.multimediaPendingFrames = () => pending.size;
  });
  await page.goto(`http://127.0.0.1:${server.address().port}`, { waitUntil: "load" });
  await page.evaluate(() => window.multimediaVerification.ready);
  const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const layout = async (name, mode, width, height) => {
    await page.setViewportSize({ width, height });
    await page.evaluate(mode => window.multimediaVerification.render(mode), mode);
    await page.waitForFunction(mode => document.querySelector(".mm-app")?.getAttribute("data-display-mode") === mode, mode);
    await settle();
    const bounds = await page.evaluate(() => {
      const visible = element => { const box = element.getBoundingClientRect(); return box.width > 0 && box.height > 0 && getComputedStyle(element).display !== "none"; };
      const overflow = [...document.querySelectorAll(".mm-icon-button,.mm-mode-controls button,.mm-transport button,.mm-button")]
        .filter(element => visible(element) && element.scrollWidth > element.clientWidth + 3)
        .map(element => element.getAttribute("aria-label") ?? element.textContent);
      const stage = document.querySelector(".mm-stage"), box = stage?.getBoundingClientRect();
      const video = stage?.querySelector("video"), media = video?.getBoundingClientRect();
      const overlay = stage?.querySelector("canvas"), overlayBox = overlay?.getBoundingClientRect();
      return { documentFits: document.documentElement.scrollWidth <= innerWidth + 1 && document.documentElement.scrollHeight <= innerHeight + 1,
        overflow, stage: box && { x: box.x, y: box.y, width: box.width, height: box.height },
        media: media && { x: media.x, y: media.y, width: media.width, height: media.height }, fit: video && getComputedStyle(video).objectFit,
        subtitleCssFontSize: overlayBox?.width > 0 ? parseFloat(overlay.getContext("2d").font) / (overlay.width / overlayBox.width) : null };
    });
    assert.equal(bounds.documentFits, true, `${name}: host bounds`);
    assert.deepEqual(bounds.overflow, [], `${name}: tool text bounds`);
    if (mode !== "audio") {
      assert.ok(bounds.stage.width > 40 && bounds.stage.height > 40, `${name}: nonzero picture viewport`);
      assert.ok(bounds.media && bounds.fit === "contain", `${name}: contained real media`);
      assert.ok(bounds.media.width <= bounds.stage.width + 1 && bounds.media.height <= bounds.stage.height + 1, `${name}: media intrinsic size cannot expand stage`);
      if (bounds.subtitleCssFontSize !== null && !name.includes("portrait")) assert.ok(bounds.subtitleCssFontSize >= 16, `${name}: readable fixed subtitle size`);
    }
    await page.screenshot({ path: resolve(output, `multimedia-${name}-20261026.png`), fullPage: true });
    evidence.cases.push({ name, bounds });
  };
  if (enhancementsOnly) {
    await page.evaluate(async () => {
      const api = window.multimediaVerification, id = api.runtime.module.snapshot().activeInstanceId;
      const entries = ["audio", "landscape", "portrait"].map((key, index) => ({ id: key,
        ref: { kind: "local", resourceId: String(index + 1), itemId: key }, title: key, availability: "unchecked" }));
      await api.runtime.module.playResourceQueue(id, { entries, startEntryId: "audio", context: { kind: "folder", id: "fixture", name: "本轮临时队列" } });
      await api.runtime.module.togglePlay(id); api.runtime.module.seek(id, 1);
      window.multimediaOriginalElement = api.players.get(id).element;
    });
    for (let index = 0; index < 3; index++) await page.locator('button[aria-label^="播放模式："]').click();
    assert.equal(await page.locator('button[aria-label="播放模式：随机播放"]').count(), 1);
    await page.getByRole("button", { name: "将队列另存为歌单", exact: true }).click();
    await page.getByRole("textbox", { name: "队列另存歌单名称", exact: true }).fill("当前队列另存 · 不改来源");
    await page.getByRole("textbox", { name: "队列另存歌单名称", exact: true }).press("Enter");
    const saved = await page.evaluate(() => {
      const snapshot = window.multimediaVerification.runtime.module.snapshot();
      return { names: snapshot.playlists.map(list => list.name), refs: snapshot.playlists[0].entries.map(entry => entry.ref.itemId), context: snapshot.instances[0].context };
    });
    assert.deepEqual(saved.refs, ["audio", "landscape", "portrait"]); assert.equal(saved.context.id, "fixture");
    evidence.cases.push({ name: "queue-save-reuses-module-playlists-without-changing-source", saved });
    await page.getByRole("button", { name: "清空播放队列", exact: true }).click();
    await page.screenshot({ path: resolve(output, "multimedia-enhancements-clear-confirm-20261026.png"), fullPage: true });
    await page.getByRole("button", { name: "取消清空播放队列", exact: true }).click();
    assert.equal(await page.evaluate(() => window.multimediaVerification.runtime.module.snapshot().instances[0].queue.length), 3);
    await page.setViewportSize({ width: 390, height: 700 });
    await page.getByRole("button", { name: "将队列另存为歌单", exact: true }).click();
    await page.screenshot({ path: resolve(output, "multimedia-enhancements-narrow-save-20261026.png"), fullPage: true });
    await page.locator(".mm-name-form").getByRole("button", { name: "取消", exact: true }).click();
    for (const [name, mode, width, height] of [["narrow-page", "page", 390, 700], ["compact-min", "compact", 360, 340],
      ["audio-min", "audio", 360, 160], ["study-min", "study", 640, 360]]) {
      await page.setViewportSize({ width, height }); await page.evaluate(mode => window.multimediaVerification.render(mode), mode); await settle();
      const baseline = await page.evaluate(() => ({ loads: window.multimediaVerification.metrics().players[0].loads, time: window.multimediaOriginalElement.currentTime }));
      const info = page.getByRole("button", { name: "更多资源信息", exact: true });
      const button = await info.boundingBox();
      assert.ok(button && button.x >= 0 && button.y >= 0 && button.x + button.width <= width + 1 && button.y + button.height <= height + 1, `${name}: new info button is visible inside the host`);
      await info.click(); await settle();
      const details = await page.locator('[aria-label="当前资源信息"]').evaluate(element => {
        const list = element.querySelector(".mm-browser-list");
        return { documentFits: document.documentElement.scrollWidth <= innerWidth + 1 && document.documentElement.scrollHeight <= innerHeight + 1,
          listFits: list.scrollWidth <= list.clientWidth + 1, scrolls: list.scrollHeight > list.clientHeight, header: element.querySelector("h1").textContent,
          resource: element.textContent, mediaElements: document.querySelectorAll("video").length };
      });
      assert.equal(details.documentFits, true); assert.equal(details.listFits, true); assert.equal(details.mediaElements, 1);
      assert.ok(details.resource.includes("音频与歌词") && details.resource.includes("资源版本"));
      await page.screenshot({ path: resolve(output, `multimedia-enhancements-details-${name}-20261026.png`), fullPage: true });
      await page.getByRole("button", { name: "返回播放器", exact: true }).focus(); await page.keyboard.press("Enter"); await settle();
      const restored = await page.evaluate(() => ({ loads: window.multimediaVerification.metrics().players[0].loads,
        time: window.multimediaOriginalElement.currentTime, same: window.multimediaVerification.players.values().next().value.element === window.multimediaOriginalElement }));
      assert.equal(restored.loads, baseline.loads); assert.equal(restored.time, baseline.time); assert.equal(restored.same, true);
      evidence.cases.push({ name: `resource-details-${name}-keyboard-return`, details, baseline, restored });
    }
    await page.evaluate(() => window.multimediaVerification.render("page")); await page.setViewportSize({ width: 1366, height: 900 }); await settle();
    await page.getByRole("button", { name: "清空播放队列", exact: true }).click();
    await page.getByRole("button", { name: "确认清空播放队列", exact: true }).click();
    await page.evaluate(() => window.multimediaVerification.runtime.module.flush());
    const cleared = await page.evaluate(() => ({ ...window.multimediaVerification.metrics(), seekDisabled: document.querySelector('[aria-label="播放进度"]').disabled }));
    assert.equal(cleared.snapshot.instances[0].queue.length, 0); assert.equal(cleared.snapshot.instances[0].current, null);
    assert.equal(cleared.snapshot.playlists.length, 1); assert.equal(cleared.snapshot.playlists[0].entries.length, 3);
    assert.equal(cleared.leaseCount, 0); assert.equal(cleared.players.length, 1); assert.equal(cleared.players[0].paused, true); assert.equal(cleared.seekDisabled, true);
    evidence.cases.push({ name: "clear-confirm-stops-and-releases-source-without-destroying-session-or-playlist", cleared });
    await page.evaluate(() => window.multimediaVerification.shutdown());
  } else if (lyricsOnly) {
    await page.evaluate(async () => {
      const api = window.multimediaVerification;
      await api.play("audio");
      const id = api.runtime.module.snapshot().activeInstanceId;
      await api.runtime.module.togglePlay(id);
      const text = Array.from({ length: 1000 }, (_, index) => `[${String(Math.floor(index / 6000)).padStart(2, "0")}:${(index / 100 % 60).toFixed(2).padStart(5, "0")}]第${index}行 · 真实时钟滚动歌词`).join("\n");
      api.runtime.presentation.importTrackBytes(id, new TextEncoder().encode(text), "scroll.lrc", "lyric", api.runtime.presentation.resourceKey(id));
      api.runtime.module.seek(id, .15);
      window.multimediaOriginalElement = api.players.get(id).element;
      window.multimediaBaselineLoads = api.metrics().players[0].loads;
      await api.runtime.module.togglePlay(id);
    });
    await page.waitForFunction(() => window.multimediaOriginalElement.currentTime > .45);
    await page.waitForFunction(() => {
      const line = document.querySelector('.mm-lyrics-scroll button[aria-current="true"]');
      return line && !line.textContent.includes("第15行");
    });
    evidence.cases.push({ name: "real-media-clock-advances-active-lyric", time: await page.evaluate(() => window.multimediaOriginalElement.currentTime) });
    await page.evaluate(async () => {
      const api = window.multimediaVerification, id = api.runtime.module.snapshot().activeInstanceId;
      await api.runtime.module.togglePlay(id); api.runtime.module.seek(id, .65);
    });
    for (const [name, mode, width, height] of [["page", "page", 1366, 900], ["compact-min", "compact", 360, 340],
      ["audio-min", "audio", 360, 160], ["study-min", "study", 640, 360], ["narrow-page", "page", 390, 700]]) {
      await page.setViewportSize({ width, height });
      await page.evaluate(mode => window.multimediaVerification.render(mode), mode);
      await settle();
      const state = await page.evaluate(() => {
        const api = window.multimediaVerification, scroll = document.querySelector(".mm-lyrics-scroll"), active = scroll?.querySelector('[aria-current="true"]');
        const panel = scroll?.getBoundingClientRect(), row = active?.getBoundingClientRect();
        const stage = document.querySelector(".mm-stage"), hidden = stage?.hidden ?? true;
        const canvas = document.querySelector(".mm-media-mount canvas");
        const pixels = canvas?.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
        return { mode: document.querySelector(".mm-app").getAttribute("data-display-mode"), hidden,
          documentFits: document.documentElement.scrollWidth <= innerWidth + 1 && document.documentElement.scrollHeight <= innerHeight + 1,
          rows: scroll?.querySelectorAll('[role="listitem"]').length ?? 0, activeText: active?.textContent ?? null,
          panel: panel && { x: panel.x, y: panel.y, width: panel.width, height: panel.height },
          row: row && { x: row.x, y: row.y, width: row.width, height: row.height },
          scrollTop: scroll?.scrollTop ?? 0, horizontalFits: !scroll || scroll.scrollWidth <= scroll.clientWidth + 1,
          canvasPainted: pixels?.some((value, index) => index % 4 === 3 && value > 0) ?? false,
          oneElement: document.querySelectorAll("video").length === 1 && api.players.get(api.runtime.module.snapshot().activeInstanceId).element === window.multimediaOriginalElement,
          loads: api.metrics().players[0].loads, baselineLoads: window.multimediaBaselineLoads,
          frames: window.multimediaPendingFrames() };
      });
      assert.equal(state.mode, mode); assert.equal(state.documentFits, true, `${name}: bounded host`);
      assert.equal(state.oneElement, true); assert.equal(state.loads, state.baselineLoads);
      assert.equal(state.canvasPainted, false, `${name}: no duplicate canvas lyric`);
      assert.equal(state.frames, 0, `${name}: paused scrolling projection has no animation clock`);
      if (mode === "audio") assert.equal(state.hidden, true, "audio view keeps only playback controls");
      else {
        assert.ok(state.activeText?.includes("第65行"), `${name}: current line survives presentation switches`);
        assert.ok(state.rows <= 20 && state.scrollTop > 0, `${name}: bounded virtual rows actually scroll`);
        assert.equal(state.horizontalFits, true);
        assert.ok(state.panel.width > 80 && state.panel.height > 30, `${name}: usable lyric viewport`);
        assert.ok(Math.abs(state.row.y + state.row.height / 2 - state.panel.y - state.panel.height / 2) <= 2, `${name}: active line is centered`);
      }
      await page.screenshot({ path: resolve(output, `multimedia-lyrics-${name}-20261026.png`), fullPage: true });
      evidence.cases.push({ name: `scrolling-lyrics-${name}`, state });
    }
    const sought = await page.locator('.mm-lyrics-scroll button[aria-current="true"]').evaluate(button => {
      const next = button.closest('[role="listitem"]').nextElementSibling?.querySelector("button");
      if (!next) throw new Error("expected the next virtual lyric row");
      const expected = Number(next.textContent.match(/第(\d+)行/)[1]) / 100;
      next.click(); return expected;
    });
    await page.waitForFunction(expected => Math.abs(window.multimediaOriginalElement.currentTime - expected) < .002, sought);
    assert.equal(await page.evaluate(() => window.multimediaVerification.metrics().players[0].loads), await page.evaluate(() => window.multimediaBaselineLoads));
    evidence.cases.push({ name: "click-lyric-seeks-original-media-owner", sought });
    await page.evaluate(() => window.multimediaVerification.shutdown());
    assert.equal(await page.evaluate(() => window.multimediaVerification.metrics().leaseCount), 0);
  } else {
  await page.evaluate(async () => {
    const api = window.multimediaVerification;
    await api.play("landscape");
    window.multimediaOriginalElement = api.players.get(api.runtime.module.snapshot().activeInstanceId).element;
  });
  await page.waitForFunction(() => window.multimediaOriginalElement.videoWidth > 0 && window.multimediaOriginalElement.currentTime > .05);
  await page.evaluate(async () => {
    const api = window.multimediaVerification, id = api.runtime.module.snapshot().activeInstanceId;
    await api.runtime.module.togglePlay(id);
    api.runtime.module.seek(id, .5);
    api.runtime.module.setNote(id, "共享内存草稿，不进入歌单存储");
    const key = api.runtime.presentation.resourceKey(id), bytes = value => new TextEncoder().encode(value);
    api.runtime.presentation.importTrackBytes(id, bytes("1\n00:00:00,000 --> 00:00:08,000\nActual subtitle"), "test.srt", "subtitle", key);
    api.runtime.presentation.importTrackBytes(id, bytes("[00:00.00]歌词第一句\n[00:03.00]歌词第二句"), "test.lrc", "lyric", key);
    api.runtime.presentation.importTrackBytes(id, bytes('<i><d p="0,1,25,16777215,0,0,user,1">Actual danmaku</d></i>'), "test.xml", "danmaku", key);
    window.multimediaBaselineLoads = api.metrics().players[0].loads;
  });
  await layout("desktop-landscape", "page", 1366, 900);
  const overlayPixels = await page.locator(".mm-media-mount canvas").evaluate(canvas => {
    const pixels = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
    return { width: canvas.width, height: canvas.height, painted: pixels.reduce((count, value, index) => count + (index % 4 === 3 && value > 0 ? 1 : 0), 0) };
  });
  assert.ok(overlayPixels.painted > 50, "real timed-text canvas has rendered pixels");
  evidence.cases.push({ name: "subtitle-lyric-danmaku-real-canvas", overlayPixels });
  for (const [name, mode, width, height] of [["compact-window", "compact", 360, 340], ["audio-window", "audio", 360, 160],
    ["study-window", "study", 640, 360], ["narrow-page", "page", 390, 844], ["narrow-study", "study", 360, 640]]) {
    await layout(name, mode, width, height);
    assert.equal(await page.evaluate(() => {
      const api = window.multimediaVerification;
      return api.metrics().players[0].loads === window.multimediaBaselineLoads &&
        api.players.get(api.runtime.module.snapshot().activeInstanceId).element === window.multimediaOriginalElement &&
        document.querySelectorAll("video").length === 1;
    }), true, `${name}: one identical element without reload`);
  }
  await page.evaluate(() => window.multimediaVerification.play("portrait"));
  await page.waitForFunction(() => window.multimediaOriginalElement.videoWidth === 180 && window.multimediaOriginalElement.videoHeight === 320);
  await page.evaluate(async () => {
    const api = window.multimediaVerification, id = api.runtime.module.snapshot().activeInstanceId;
    await api.runtime.module.togglePlay(id);
    api.runtime.module.rate(id, 1.5); api.runtime.module.volume(id, .25);
  });
  await layout("portrait-study", "study", 900, 520);
  const portrait = await page.evaluate(() => {
    const video = window.multimediaOriginalElement, canvas = document.createElement("canvas");
    canvas.width = 90; canvas.height = 160;
    canvas.getContext("2d").drawImage(video, 0, 0, 90, 160);
    const data = canvas.getContext("2d").getImageData(0, 0, 90, 160).data;
    return { width: video.videoWidth, height: video.videoHeight, rate: video.playbackRate, volume: video.volume,
      colorfulPixels: data.reduce((sum, value, index) => sum + (index % 4 !== 3 && value > 30 ? 1 : 0), 0) };
  });
  assert.ok(portrait.colorfulPixels > 1000, "portrait video decoded actual nonblank frames");
  assert.equal(portrait.rate, 1.5); assert.equal(portrait.volume, .25);
  evidence.cases.push({ name: "portrait-decoder-controls", portrait });
  await page.evaluate(() => window.multimediaVerification.play("audio"));
  await page.waitForFunction(() => window.multimediaOriginalElement.videoWidth === 0 && window.multimediaOriginalElement.currentTime > .05);
  await layout("audio-source-page", "page", 1366, 900);
  const fiveStart = Date.now();
  await page.evaluate(async () => {
    const api = window.multimediaVerification, first = api.runtime.module.snapshot().activeInstanceId;
    for (let index = 0; index < 4; index++) {
      const id = api.runtime.module.createInstance();
      await api.play("audio", id);
    }
    api.render("page", first);
    const key = api.runtime.presentation.resourceKey(first);
    api.runtime.presentation.importTrackBytes(first, new TextEncoder().encode("[00:00.00]后台播放测试"), "background.lrc", "lyric", key);
  });
  await settle();
  const five = await page.evaluate(() => window.multimediaVerification.metrics());
  assert.equal(five.players.length, 5);
  assert.equal(five.leaseCount, 5);
  assert.ok(five.players.every(player => !player.paused && player.readyState >= 2), "five independent real decoders are playing");
  assert.equal(await page.evaluate(() => window.multimediaVerification.runtime.module.createInstance()), null);
  evidence.cases.push({ name: "five-real-decoder-instances", creationMs: Date.now() - fiveStart, metrics: five });
  await page.evaluate(() => window.multimediaVerification.hide());
  await page.waitForTimeout(200);
  const hidden = await page.evaluate(() => ({ ...window.multimediaVerification.metrics(), frames: window.multimediaPendingFrames() }));
  assert.ok(hidden.players.every(player => !player.paused), "closing a view must not stop module playback");
  assert.equal(hidden.frames, 0, "hidden presentation must release overlay RAF work");
  evidence.cases.push({ name: "view-close-keeps-playback-stops-drawing", metrics: hidden });
  await page.evaluate(() => window.multimediaVerification.shutdown());
  const disposed = await page.evaluate(() => ({ ...window.multimediaVerification.metrics(), mediaElements: document.querySelectorAll("video,audio").length,
    parkingElements: document.querySelectorAll("[data-multimedia-parking]").length }));
  assert.equal(disposed.leaseCount, 0); assert.equal(disposed.players.length, 0);
  assert.equal(disposed.mediaElements, 0); assert.equal(disposed.parkingElements, 0);
  evidence.cases.push({ name: "explicit-dispose-releases-all-media-and-leases", metrics: disposed });
  }
  assert.deepEqual(errors, []);
  evidence.status = "passed";
} catch (error) {
  evidence.status = "failed"; evidence.failure = error.stack ?? String(error);
  throw error;
} finally {
  evidence.finishedAt = new Date().toISOString();
  await writeFile(resolve(output, "browser-results.json"), JSON.stringify(evidence, null, 2) + "\n");
  await browser?.close();
  await new Promise(done => server.close(done));
}
process.stdout.write(JSON.stringify({ status: evidence.status, cases: evidence.cases.length, errors, output }) + "\n");
