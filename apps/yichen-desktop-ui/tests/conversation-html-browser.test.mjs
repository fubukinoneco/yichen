import assert from "node:assert/strict";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";

const origin = "https://conversation-html-fixture.invalid";
const missingResource = "https://conversation-html-resource.invalid/placeholder";
const title = "HTML counter fixture";
const preview = "Run this local counter to see its controls.";
const preceding = "This earlier assistant answer remains intact.";
const following = "This later assistant answer remains intact.";
const prose = "Ordinary text continues after the program.";
const other = "This is the other conversation.";
const denied = [
  "fetch", "XMLHttpRequest", "WebSocket", "EventSource", "Worker", "SharedWorker", "importScripts", "postMessage",
  "localStorage", "sessionStorage", "indexedDB", "caches", "navigator", "Notification", "showOpenFilePicker",
  "showSaveFilePicker", "FileSystemHandle", "__TAURI__", "__TAURI_INTERNALS__", "chrome",
];

const demo = `<!doctype html><html><head><meta charset="utf-8">
<script src="${missingResource}/script.js"></script>
<style>
  @import url("${missingResource}/style.css");
  #result {color: rgb(22, 61, 41); background-image: url("${missingResource}/image")}
  #paint {border: 1px solid #52665c}
</style></head><body>
<main>
  <h2 id="guest-heading">Local counter</h2>
  <label>Quantity <input id="quantity" type="number" min="1" max="12" value="2"></label>
  <label>Double <input id="double" type="checkbox"></label>
  <label>Ink <select id="ink"><option value="green">Green</option><option value="red">Red</option></select></label>
  <button id="add" type="button">Add quantity</button>
  <p id="result"></p>
  <canvas id="paint" width="96" height="40"></canvas>
  <p id="ticks"></p><p id="permissions"></p><p id="module-state"></p>
  <a id="external" href="${missingResource}/link" target="_blank" download>Blocked example link</a>
  <img id="external-image" src="${missingResource}/markup-image" alt="Mock external image">
  <iframe src="${missingResource}/frame" allow="camera; microphone"></iframe>
  <input id="local-file" type="file" aria-label="File probe">
</main>
<script>
  const get = id => document.getElementById(id);
  let total = 0;
  const paint = document.querySelector("canvas").getContext("2d");
  function draw() {
    get("result").textContent = "Total: " + total + "; next: " + Number(get("quantity").value) * (get("double").checked ? 2 : 1);
    paint.clearRect(0, 0, 96, 40);
    paint.fillStyle = get("ink").value === "red" ? "#a3342a" : "#176f46";
    paint.fillRect(3, 3, 30 + total, 24);
  }
  get("quantity").addEventListener("input", draw);
  get("double").addEventListener("change", draw);
  get("ink").addEventListener("change", draw);
  get("add").addEventListener("click", () => {
    total += Number(get("quantity").value) * (get("double").checked ? 2 : 1);
    draw();
  });
  document.addEventListener("DOMContentLoaded", () => {
    draw();
    const found = ${JSON.stringify(denied)}.filter(name => typeof globalThis[name] !== "undefined");
    const local = window === self && window === top && window === parent && document.defaultView === window;
    const hostVisible = "__conversationHtmlQa" in window || document.getElementById("host-only") !== null;
    get("permissions").textContent = JSON.stringify({ exposed: found, local, hostVisible });
    let count = 0;
    setInterval(() => { get("ticks").textContent = String(++count); }, 45);
  });
</script>
<script type="module">document.getElementById("module-state").textContent = "Inline module ready";</script>
</body></html>`;

const loop = `<!doctype html><html><body><button id="loop">Start a non-terminating calculation</button>
<button id="resize">Toggle</button><div id="detail"></div>
<script>
document.getElementById("resize").addEventListener("click", () => {
  const detail = document.getElementById("detail");
  detail.textContent = detail.textContent ? "" : "Detail ".repeat(500);
});
document.getElementById("loop").addEventListener("click", () => { while (true) {} });</script></body></html>`;
const htmlFence = (title, preview, html) => ["```yc1", JSON.stringify({ type: "html", title, preview, html }), "```"].join("\n");
const answer = [
  "## Self-contained browser fixture",
  htmlFence(title, preview, demo),
  htmlFence("Execution limit fixture", "An unbounded calculation must stop locally.", loop),
  `**${prose}**`,
].join("\n\n");
const prompt = "Please show a local calculator.";

const fixture = `
  import { useState } from "react";
  import { createRoot } from "react-dom/client";
  import { mockIPC } from "@tauri-apps/api/mocks";
  import "./apps/yichen-desktop-ui/src/design/tokens.css";
  import "./apps/yichen-desktop-ui/src/styles.css";
  import "./apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css";
  import { aiFloatingReducer, initialAiFloatingState } from "./apps/yichen-desktop-ui/src/ai/ai-floating-state.js";
  import { AiConversationSurface } from "./apps/yichen-desktop-ui/src/ui/ai-floating-layer.js";
  import { InteractiveMessages } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-messages.js";
  import { interactiveCompletedRounds } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-rounds.js";
  import { interactiveTurnKey } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-transcript.js";

  const data = ${JSON.stringify({ answer, prompt, preceding, following, other })};
  const view = new URL(location.href).searchParams.get("view");
  const qa = window.__conversationHtmlQa = { ipc: [], setPhase: undefined };
  const workspaceId = "a".repeat(32), sessionId = "b".repeat(32), otherSessionId = "c".repeat(32);
  const requestId = "html-fixture";
  mockIPC((command, args) => {
    qa.ipc.push(command);
    if (command === "beichen_visible_text_subscribe") {
      if (args.sessionId === sessionId) queueMicrotask(() => {
        window.__TAURI_INTERNALS__.runCallback(args.channel.id, { index: 0, message: null });
      });
      return null;
    }
    if (command === "beichen_visible_text_read") return {
      request_id: requestId, run_id: "run_" + "d".repeat(32), attempt_id: "html-fixture-attempt",
      sequence: 1, prior_text_utf16: 0, text: data.answer,
    };
    if (command === "beichen_visible_text_unsubscribe") return null;
    throw new Error("Unexpected fixture IPC: " + command);
  }, { shouldMockEvents: true });
  const archive = (id, text) => ({
    id: id + ":assistant", requestId: id, role: "assistant", nativePublicBody: true, attachments: [],
    blocks: [{ kind: "text", text }], createdAtUnixMs: 1,
  });
  const earlier = archive("earlier", data.preceding), later = archive("later", data.following);
  const base = { ...initialAiFloatingState, open: true, conversationView: "conversation", historyScope: "html-fixture-owner",
    activeSessionId: sessionId, messages: [earlier] };
  const started = aiFloatingReducer(base, {
    type: "ai.request_started", requestId, sessionId, text: data.prompt, attachments: [],
  });
  const update = (kind, sidecar_sequence, text) =>
    ({ request_id: requestId, kind, sidecar_sequence, text, code: null, attachment: null, progress: null });
  const streaming = aiFloatingReducer(started, { type: "ai.conversation_update", update: update("started", null, null) });
  const completed = aiFloatingReducer(streaming, { type: "ai.terminal_delivery_received", delivery: {
    delivery_id: requestId, session_id: sessionId, user_text: data.prompt, attachments: [],
    created_at_unix_ms: 1, updates: [update("started", null, null), update("delta", 1, data.answer), update("completed", null, null)],
  } });
  const history = aiFloatingReducer(base, { type: "ai.history_messages_loaded", sessionId, prepend: false,
    messages: [...completed.messages, later], nextCursor: null });
  const switched = { ...base, activeSessionId: otherSessionId, messages: [archive("elsewhere", data.other)] };
  const activityContext = {
    projection: { schema_version: 1, surface: { kind: "full_page", surface_id: "conversation", title: "Fixture dialogue" },
      workspace: null, component: null, selection: null, available_capabilities: [], fields: [] },
    authorized_objects: [],
  };
  const noop = async () => {};
  function Beichen({ phase }) {
    const state = phase === "stream" ? streaming : phase === "complete" ? { ...completed, messages: [...completed.messages, later] }
      : phase === "history" ? history : switched;
    return <AiConversationSurface state={state} activityContext={activityContext} dispatch={() => {}}
      nativeSessionVerified visibleConversationContext={{ workspaceId, ownership: undefined }} richMediaEnabled={false}
      onSend={noop} onVoiceCaptured={noop} onRespondInteraction={noop} onLoadOlderMessages={noop}
      onRefreshAppearance={noop} onCancel={noop} onPickAttachments={noop} onDropPaths={noop}
      onRemoveAttachment={noop} onSaveAttachment={noop} />;
  }
  const ref = n => ({ turn_id: String(n).repeat(32), turn_epoch: "e".repeat(32) });
  const row = (n, text, complete, role = "assistant") => {
    const id = String(n).repeat(32);
    return { kind: "message", key: "message/" + id, message: {
      ...ref(n), message_id: id, role, text, complete, nextPart: 1, attachmentIds: [],
      ...(role === "assistant" ? { item_id: id, channel: "final_answer" } : {}),
    } };
  };
  function Workbench({ phase }) {
    const other = phase === "elsewhere";
    const final = phase !== "stream";
    const rows = other ? [row(8, data.other, true)] : [row(1, data.preceding, true),
      row(2, data.prompt, true, "user"), row(3, data.answer, final), ...(final ? [row(4, data.following, true)] : [])];
    const turns = new Map([[interactiveTurnKey(ref(3)), { ...ref(3), state: final ? "completed" : "waiting_model",
      code: null, ...(final ? { final_item_id: "3".repeat(32) } : {}) }]]);
    return <InteractiveMessages rows={rows} turns={turns} rounds={interactiveCompletedRounds(rows, turns)}
      expressionScope={"fixture-owner/" + workspaceId + "/" + (other ? otherSessionId : sessionId)} />;
  }
  function App() {
    const [phase, setPhase] = useState("stream");
    qa.setPhase = setPhase;
    return <main className="ui-next desktop-ui-v2" data-color-scheme="light" data-phase={phase}>
      <div id="host-only" hidden>Host-only synthetic sentinel</div>
      {view === "beichen" ? <Beichen phase={phase} /> : <Workbench phase={phase} />}
    </main>;
  }
  createRoot(document.getElementById("root")).render(<App />);
`;

const pageHtml = `<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><link rel="stylesheet" href="/desktop-v2.css">
<style>main.ui-next{min-inline-size:0;max-inline-size:920px;height:100vh;margin-inline:auto;
  padding:12px 16px;overflow:auto;background:var(--color-surface-content)}</style>
</head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>`;

const exact = { exact: true };
const runButton = group => group.getByRole("button", { name: "\u9694\u79bb\u8fd0\u884c", ...exact });
const stopButton = group => group.getByRole("button", { name: "\u505c\u6b62", ...exact });
const phases = ["stream", "complete", "elsewhere", "history"];

async function phase(page, phase) {
  assert.ok(phases.includes(phase));
  await page.evaluate(next => window.__conversationHtmlQa.setPhase(next), phase);
  await page.locator(`main[data-phase="${phase}"]`).waitFor();
}

async function idle(page, group, path, label) {
  await runButton(group).waitFor();
  assert.equal(await group.locator("iframe").count(), 0, label);
  assert.equal(page.workers().filter(worker => new URL(worker.url()).pathname === path).length, 0, label);
}

async function collectCanvas(canvas) {
  return canvas.evaluate(element => {
    const { width, height } = element;
    return { width, height, pixel: Array.from(element.getContext("2d").getImageData(8, 8, 1, 1).data) };
  });
}

async function paintedPixels(page, image, pixel) {
  await image.waitFor();
  await image.evaluate(element => element.decode());
  const png = await image.screenshot();
  const matching = await page.evaluate(async ({ base64, pixel }) => {
    const png = Uint8Array.from(atob(base64), character => character.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([png], { type: "image/png" }));
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    const context = canvas.getContext("2d");
    context.drawImage(bitmap, 0, 0);
    bitmap.close();
    const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
    let matching = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (pixel.every((value, channel) => Math.abs(value - data[i + channel]) <= 2)) matching++;
    }
    return matching;
  }, { base64: png.toString("base64"), pixel });
  assert.ok(matching > 120, "the generated canvas bitmap is visibly painted in the scriptless frame");
  return matching;
}

async function runDemo({ page, group, path }) {
  const [worker] = await Promise.all([
    page.waitForEvent("worker", { predicate: worker => new URL(worker.url()).pathname === path }),
    runButton(group).click(),
  ]);
  const frame = group.frameLocator("iframe");
  await frame.getByRole("heading", { name: "Local counter", ...exact }).waitFor();
  await frame.getByText("Inline module ready", exact).waitFor();
  return { worker, frame };
}

async function verify(page, path, evidence, name, result) {
  const group = page.getByRole("group", { name: title, ...exact });
  const limit = page.getByRole("group", { name: "Execution limit fixture", ...exact });
  const tail = page.getByText(prose, exact);
  const prev = page.getByText(preceding, exact), next = page.getByText(following, exact);
  await page.getByText(preview, exact).waitFor();
  await tail.waitFor();
  assert.equal(await runButton(group).count(), 0, "a complete fence in a live draft cannot run");
  assert.equal(await page.locator("iframe").count(), 0, "streaming must not create a frame");
  assert.deepEqual(result.workers, [], "streaming must not start a worker");
  result.streaming = { previewOnly: true };

  await phase(page, "complete");
  await idle(page, group, path, "terminal answer still requires an explicit click");
  await next.waitFor();
  const { worker, frame } = await runDemo({ page, group, path });
  assert.equal(await group.locator("iframe").getAttribute("sandbox"), "allow-same-origin");
  assert.equal(await group.locator("iframe").getAttribute("referrerpolicy"), "no-referrer");
  await frame.getByText("Total: 0; next: 2", exact).waitFor();
  const initial = await collectCanvas(frame.locator("canvas"));
  assert.deepEqual(initial, { width: 96, height: 40, pixel: [23, 111, 70, 255] });
  const bitmap = frame.locator('canvas > img[src^="blob:"]');
  const initialPaintedPixels = await paintedPixels(page, bitmap, initial.pixel);
  const initialSrc = await bitmap.getAttribute("src");
  assert.equal(await frame.locator("#result").evaluate(element => getComputedStyle(element).color), "rgb(22, 61, 41)");

  await frame.getByRole("spinbutton", { name: "Quantity", ...exact }).fill("5");
  await frame.getByRole("checkbox", { name: "Double", ...exact }).check();
  await frame.getByRole("combobox", { name: "Ink", ...exact }).press("End");
  await frame.getByRole("button", { name: "Add quantity", ...exact }).click();
  await frame.getByText("Total: 10; next: 10", exact).waitFor();
  const adjusted = await collectCanvas(frame.locator("canvas"));
  assert.deepEqual(adjusted, { width: 96, height: 40, pixel: [163, 52, 42, 255] });
  const nextBitmap = frame.locator(`canvas > img[src^="blob:"]:not([src=${JSON.stringify(initialSrc)}])`);
  const adjustedPaintedPixels = await paintedPixels(page, nextBitmap, adjusted.pixel);
  assert.equal(await frame.getByRole("spinbutton", { name: "Quantity", ...exact }).inputValue(), "5");
  assert.equal(await frame.getByRole("checkbox", { name: "Double", ...exact }).isChecked(), true);
  assert.equal(await frame.getByRole("combobox", { name: "Ink", ...exact }).inputValue(), "red");
  await frame.locator("#ticks", { hasText: /^(?:[2-9]|[1-9][0-9]+)$/u }).waitFor({ state: "attached" });
  result.running = { initial, adjusted, total: await frame.locator("#result").textContent(),
    ticks: Number(await frame.locator("#ticks").textContent()), inlineModule: true, initialPaintedPixels, adjustedPaintedPixels };

  const guest = JSON.parse(await frame.locator("#permissions").textContent());
  const rendered = await frame.locator("body").evaluate(body => {
    const frameDocument = body.ownerDocument;
    const link = body.querySelector("#external");
    const fileInput = body.querySelector("#local-file");
    return {
      url: frameDocument.URL,
      policy: frameDocument.querySelector('meta[http-equiv="Content-Security-Policy"]').content,
      restrictedNodes: body.querySelectorAll("script, iframe, object, embed, link, #external-image").length,
      ownedCanvasBitmaps: body.querySelectorAll('canvas > img[src^="blob:"]').length,
      imageCount: body.querySelectorAll("img").length,
      href: link.getAttribute("href"), target: link.getAttribute("target"), download: link.getAttribute("download"),
      backgroundImage: getComputedStyle(body.querySelector("#result")).backgroundImage,
      fileType: fileInput.type, fileDisabled: fileInput.disabled,
    };
  });
  assert.deepEqual(guest, { exposed: [], local: true, hostVisible: false });
  assert.equal(rendered.url, "about:srcdoc");
  assert.match(rendered.policy, /default-src 'none'.*form-action 'none'/u);
  assert.deepEqual({ ...rendered, url: undefined, policy: undefined }, {
    url: undefined, policy: undefined, restrictedNodes: 0, ownedCanvasBitmaps: 1, imageCount: 1, href: null, target: null, download: null,
    backgroundImage: "none", fileType: "text", fileDisabled: true,
  });
  await frame.locator("#external").click();
  result.boundary = { denied, guest, rendered };
  result.layout = await group.evaluate(element => {
    const rect = element.getBoundingClientRect();
    const iframe = element.querySelector("iframe");
    const iframeRect = iframe.getBoundingClientRect();
    return { viewport: innerWidth, groupWidth: rect.width, frameWidth: iframeRect.width,
      frameFitsGroup: iframeRect.left >= rect.left - 1 && iframeRect.right <= rect.right + 1 };
  });
  assert.ok(result.layout.frameFitsGroup && result.layout.groupWidth <= result.layout.viewport, "rendered app fits the reply");
  await group.screenshot({ path: resolve(evidence, `${name}-running.png`) });

  await Promise.all([once(worker, "close", { signal: AbortSignal.timeout(5_000) }), stopButton(group).click()]);
  await idle(page, group, path, "explicit stop releases the native Worker target and frame");
  const resumed = await runDemo({ page, group, path });
  await resumed.frame.getByText("Total: 0; next: 2", exact).waitFor();
  await Promise.all([once(resumed.worker, "close", { signal: AbortSignal.timeout(5_000) }), phase(page, "elsewhere")]);
  await page.getByText(other, exact).waitFor();
  assert.equal(await group.count(), 0);
  const count = result.workers.length;
  await phase(page, "history");
  await idle(page, group, path, "opening history never runs a previous HTML app");
  assert.equal(result.workers.length, count);
  result.lifecycle = { manualStop: true, restartReset: true, switchClosed: true, historyIdle: true };

  const [loopWorker] = await Promise.all([
    page.waitForEvent("worker", { predicate: entry => new URL(entry.url()).pathname === path }),
    runButton(limit).click(),
  ]);
  const terminate = limit.frameLocator("iframe").getByRole("button", { name: "Start a non-terminating calculation" });
  await terminate.waitFor();
  await page.waitForFunction(() => [...document.querySelectorAll("iframe")].some(frame =>
    frame.contentDocument?.getElementById("loop") && frame.clientHeight > 0 && frame.clientHeight < 120));
  result.layout.shortHeight = await limit.locator("iframe").evaluate(node => node.clientHeight);
  assert.ok(result.layout.shortHeight >= (await terminate.boundingBox()).height);
  const toggle = limit.frameLocator("iframe").locator("#resize");
  await toggle.click();
  await page.waitForFunction(() => [...document.querySelectorAll("iframe")].some(frame =>
    frame.contentDocument?.getElementById("detail") && frame.clientHeight >= 250 &&
    frame.contentDocument.documentElement.scrollHeight > frame.clientHeight));
  result.layout.tallHeight = await limit.locator("iframe").evaluate(node => node.clientHeight);
  assert.ok(result.layout.tallHeight <= 448);
  await toggle.click();
  await page.waitForFunction(height => [...document.querySelectorAll("iframe")].some(frame =>
    frame.contentDocument?.getElementById("detail") && frame.clientHeight === height), result.layout.shortHeight);
  const start = performance.now();
  const limitMessage = limit.getByText("\u7a0b\u5e8f\u8d85\u51fa\u8fd0\u884c\u9650\u5236\uff0c\u5df2\u505c\u6b62\u3002", exact);
  await Promise.all([once(loopWorker, "close", { signal: AbortSignal.timeout(5_000) }),
    terminate.click().then(() => limitMessage.waitFor({ timeout: 4_000 }))]);
  result.loop = { reapedMs: Math.round(performance.now() - start), status: await limit.getByRole("status").textContent() };
  await idle(page, limit, path, "non-terminating event releases worker and frame, without a reload");
  assert.equal(await tail.evaluate(node => node.tagName), "STRONG");
  for (const item of [prev, tail, next]) await item.waitFor();
  const recovered = await runDemo({ page, group, path });
  await Promise.all([once(recovered.worker, "close", { signal: AbortSignal.timeout(5_000) }), stopButton(group).click()]);
  await idle(page, group, path, "another HTML app still runs and stops after the execution limit");
  result.loop.neighborsIntact = true;
  result.loop.nextRunSucceeded = true;
}

test("real Beichen and Workbench message surfaces run self-contained HTML in the packaged VM on Chromium", { timeout: 90_000 }, async t => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT, evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(scratch && evidence && basename(scratch) === "scratch" && basename(evidence) === "evidence" &&
    dirname(scratch) === dirname(evidence) && dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"),
  "Use python -B tools/dev/workspace_artifacts.py run -- node --test apps/yichen-desktop-ui/tests/conversation-html-browser.test.mjs");
  const require = createRequire(import.meta.url);
  const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  const executablePath = process.env.YICHEN_BROWSER_EXECUTABLE_PATH;
  const native = resolve(root, "apps/yichen-desktop/src-tauri");
  const { app: { security: { csp: pagePolicy } } } = JSON.parse(await readFile(resolve(native, "tauri.conf.json"), "utf8"));
  const policySource = await readFile(resolve(native, "src/conversation_html.rs"), "utf8");
  const workerPath = /^const WORKER: &str = "([^"]+)";$/mu.exec(policySource)?.[1];
  const workerPolicy = /^const POLICY: &str = "([^"]+)";$/mu.exec(policySource)?.[1];
  assert.equal(workerPath, "/assets/html-vm-worker.js");
  assert.equal(workerPolicy, "default-src 'none'; script-src 'wasm-unsafe-eval'; connect-src 'none'; worker-src 'none'; base-uri 'none'");
  assert.doesNotMatch(pagePolicy, /(?:'unsafe-eval'|'wasm-unsafe-eval')/u);
  const options = await createBuildOptions(scratch, { production: true, splitting: false, entryPointNames: ["html-vm-worker"] });
  const { outputFiles: workerFiles } = await build({ ...options, sourcemap: false, write: false, logLevel: "warning" });
  assert.deepEqual(workerFiles.map(asset => basename(asset.path)), [basename(workerPath)], "worker must not require sibling scripts or a separate Wasm asset");
  const { outputFiles } = await build({ ...options, entryPoints: [],
    stdin: { contents: fixture, sourcefile: "conversation-html-fixture.tsx", loader: "tsx", resolveDir: root },
    outfile: resolve(scratch, "fixture.js"), outdir: undefined, sourcemap: false, write: false, logLevel: "warning" });
  const assets = new Map(outputFiles.map(asset => [`/${basename(asset.path)}`, asset.contents]));
  assets.set("/desktop-v2.css", await readFile(resolve(root, "apps/yichen-desktop-ui/src/design/desktop-v2.css")));
  const report = { scope: "Production React message components and packaged worker; synthetic state and Tauri visible-text IPC, no provider or native WebView2",
    pagePolicy, workerPolicy, workerBytes: workerFiles[0].contents.length, cases: {} };
  let browser;
  try {
    browser = await chromium.launch({ headless: true, executablePath,
      args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
    report.browser = browser.version();
    for (const [name, viewport] of [["beichen", { width: 1280, height: 900 }], ["workbench", { width: 420, height: 820 }]]) {
      await t.test(name, async () => {
        const context = await browser.newContext({ viewport, serviceWorkers: "block", deviceScaleFactor: 1 });
        const result = report.cases[name] = { viewport, errors: [], scriptlessFrameBlocks: 0,
          rejectedRequests: [], workers: [], closedWorkers: 0, sideEffects: [] };
        await context.route("**/*", async route => {
          const req = route.request(), url = new URL(req.url());
          if (url.origin === origin && url.pathname === "/") return route.fulfill({ body: pageHtml,
            contentType: "text/html; charset=utf-8", headers: { "Content-Security-Policy": pagePolicy } });
          if (url.origin === origin && url.pathname === workerPath && !url.search && req.method() === "GET") return route.fulfill({
            body: Buffer.from(workerFiles[0].contents), contentType: "text/javascript; charset=utf-8",
            headers: { "Content-Security-Policy": workerPolicy, "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store" },
          });
          const asset = url.origin === origin ? assets.get(url.pathname) : undefined;
          if (asset) return route.fulfill({ body: Buffer.from(asset), contentType: url.pathname.endsWith(".css") ? "text/css" : "text/javascript" });
          result.rejectedRequests.push(url.href);
          return route.abort();
        });
        const page = await context.newPage();
        page.setDefaultTimeout(8_000);
        page.on("pageerror", error => result.errors.push(error.message));
        page.on("console", entry => {
          if (entry.type() !== "error") return;
          // Chromium reports automation-side script attempts in the intentionally scriptless frame.
          if (entry.text() === "Blocked script execution in 'about:srcdoc' because the document's frame is sandboxed and the 'allow-scripts' permission is not set.") {
            result.scriptlessFrameBlocks++;
          } else result.errors.push(entry.text());
        });
        page.on("worker", worker => {
          result.workers.push(worker.url());
          worker.on("close", () => { result.closedWorkers++; });
        });
        page.on("popup", () => result.sideEffects.push("popup"));
        page.on("download", () => result.sideEffects.push("download"));
        page.on("filechooser", () => result.sideEffects.push("filechooser"));
        page.on("dialog", async dialog => { result.sideEffects.push(dialog.type()); await dialog.dismiss(); });
        try {
          await page.goto(`${origin}/?view=${name}`);
          await verify(page, workerPath, evidence, name, result);
          result.ipc = await page.evaluate(() => window.__conversationHtmlQa.ipc);
          if (name === "beichen") {
            assert.ok(result.ipc.includes("beichen_visible_text_read"), "native draft used the real visible-text hook");
            assert.deepEqual(result.ipc.filter(command => !["beichen_visible_text_subscribe", "beichen_visible_text_read",
              "beichen_visible_text_unsubscribe"].includes(command)), []);
          } else assert.deepEqual(result.ipc, [], "Workbench presentation should not invoke native commands");
          assert.deepEqual(result.workers, Array(4).fill(origin + workerPath));
          assert.equal(result.closedWorkers, result.workers.length);
          assert.deepEqual({ errors: result.errors, rejectedRequests: result.rejectedRequests, sideEffects: result.sideEffects },
            { errors: [], rejectedRequests: [], sideEffects: [] });
          assert.equal(page.url(), `${origin}/?view=${name}`, "no guest-driven top-level navigation");
        } catch (error) {
          result.failure = String(error);
          result.ipc ??= await page.evaluate(() => window.__conversationHtmlQa?.ipc).catch(() => null);
          await page.screenshot({ path: resolve(evidence, `${name}-failure.png`), timeout: 2_000 }).catch(() => {});
          throw error;
        } finally {
          await context.close();
        }
      });
    }
  } finally {
    await browser?.close();
    await writeFile(resolve(evidence, "conversation-html-browser.json"), JSON.stringify(report, null, 2));
  }
});
