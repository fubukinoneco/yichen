import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import test from "node:test";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const source = name => readFileSync(new URL("../../core/beichen_hub/native_ui/" + name, import.meta.url), "utf8");
const tick = () => new Promise(resolve => setImmediate(resolve));
const plain = value => JSON.parse(JSON.stringify(value));
const scope = { person_id: "synthetic-owner", personal_workspace_id: "synthetic-workspace", identity_epoch: 1, worker_generation: 1 };
const snapshot = {
  rows: ["current_inner_state", "ideas_and_wishes", "temporary_memo", "self_reflection_reference", "interests_and_arrangements", "emotion_calibration"].map(field_key => ({
    field_key, display_name: field_key, content: "saved " + field_key, reason: null,
    revision: 0, modified_at: null, modified_by: "synthetic-owner",
  })),
  total: 6, prompt: { source: "configuration", content: "synthetic prompt" },
};
const failure = code => Object.assign(new Error(code), { code });

function fixture() {
  const dom = new JSDOM('<!doctype html><iframe></iframe>', { url: "https://desktop.invalid", runScripts: "outside-only" });
  const parent = dom.window, win = parent.document.querySelector("iframe").contentWindow;
  win.document.body.innerHTML = '<main id="app"></main>';
  const timers = new Map(), cleanups = [], calls = [], delays = [];
  let sequence = 0, current = true, refresh = null, guardCalls = 0, networkCalls = 0;
  let read = async () => plain(snapshot), save = async () => { throw failure("xingshi.formal.notebook_save_failed"); };
  const viewScope = { isCurrent: () => current, onCleanup: callback => { cleanups.push(callback); return () => {}; } };
  Object.assign(win, {
    app: win.document.querySelector("#app"), embedded: true,
    byId: id => win.document.getElementById(id),
    captureSettingsView: () => viewScope,
    escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, char => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]),
    refreshToolbarMarkup: () => '<button data-refresh-now>refresh</button>',
    createRefreshController: options => { refresh = options.refresh; return { bind() {} }; },
    mountV3PageFrame() {},
    BeichenTableFields: { renderReadonly: () => "synthetic metadata" },
    xingshiExternalAccess: {
      guard: callback => { guardCalls++; return callback(); },
      available: () => true, bindView() {},
    },
    fetch() { networkCalls++; throw new Error("offline fixture must not fetch"); },
  });
  win.setTimeout = (callback, milliseconds) => { const id = ++sequence; timers.set(id, { callback, milliseconds }); return id; };
  win.clearTimeout = id => timers.delete(id);
  win.crypto.randomUUID = () => "synthetic-request-" + ++sequence;
  win.HTMLDialogElement.prototype.showModal = function() { this.open = true; };
  win.HTMLDialogElement.prototype.close = function() { this.open = false; };
  const respond = data => win.dispatchEvent(new win.MessageEvent("message", { source: parent, origin: "https://desktop.invalid", data }));
  parent.postMessage = (request, origin) => {
    assert.equal(origin, "https://desktop.invalid");
    calls.push(plain(request));
    const run = request.action === "notebook_read" ? read : request.action === "notebook_save" ? save
      : async () => { throw failure("beichen.operation_busy"); };
    Promise.resolve().then(() => run(request)).then(result => respond({
      source: "yichen.desktop.beichen_settings", version: 1, request_id: request.request_id, ok: true, result,
    }), error => respond({
      source: "yichen.desktop.beichen_settings", version: 1, request_id: request.request_id, ok: false, error_code: error.code,
    }));
  };
  win.eval(source("bridges.js") + "\n" + source("formal-tables.js") + "\n" + source("xingshi-manual.js")
    + "\nwindow.testSettingsHostRequest = beichenSettingsHostRequest;");
  respond({ source: "yichen.desktop.beichen_settings", version: 1, ready: true });
  const changeScope = next => respond({ source: "yichen.desktop.xingshi_formal", version: 1, ready: true, display_scope: next });
  changeScope(scope);
  return {
    win, calls, timers, delays,
    setRead: callback => { read = callback; }, setSave: callback => { save = callback; },
    mount: () => win.loadXingshiNotebook(), refresh: () => refresh(),
    reader: () => win.createXingshiNotebookReader(viewScope),
    changeScope,
    leave() { current = false; for (const cleanup of cleanups) cleanup(); },
    async advance() {
      const next = [...timers.entries()].find(([, timer]) => timer.milliseconds < 1000);
      assert.ok(next, "expected a bounded busy delay");
      const [id, timer] = next; timers.delete(id); delays.push(timer.milliseconds); timer.callback(); await tick();
    },
    guardCalls: () => guardCalls, networkCalls: () => networkCalls,
    close() { for (const cleanup of cleanups) cleanup(); dom.window.close(); },
  };
}

test("notebook busy waits are bounded and preserve existing rows instead of a page error", async () => {
  const h = fixture();
  try {
    let attempts = 0;
    h.setRead(async () => { if (++attempts < 3) throw failure("beichen.operation_busy"); return plain(snapshot); });
    const mounting = h.mount(); await tick();
    assert.match(h.win.app.textContent, /正在等待读取/);
    assert.equal(h.win.app.querySelector('[role="alert"]'), null);
    await h.advance(); await h.advance(); await mounting;
    assert.deepEqual(h.delays, [250, 500]);
    assert.equal(attempts, 3);
    const row = h.win.app.querySelector(".xingshiRecordPreview");
    h.setRead(async () => { throw failure("beichen.operation_busy"); });
    const refreshing = h.refresh(); await tick();
    assert.equal(h.win.app.querySelector(".xingshiRecordPreview"), row);
    await h.advance(); await h.advance(); await refreshing;
    assert.equal(h.win.app.querySelector(".xingshiRecordPreview"), row);
    assert.match(h.win.document.getElementById("notebookPageState").textContent, /暂未更新.*手动刷新/);
    assert.equal(h.win.app.querySelector('[role="alert"]'), null);
    assert.equal(h.calls.length, 6); assert.equal(h.guardCalls(), 6); assert.equal(h.timers.size, 0);
    assert.equal(h.networkCalls(), 0);
  } finally { h.close(); }
});

test("an initially persistent notebook busy state does not fabricate empty data", async () => {
  const h = fixture();
  try {
    h.setRead(async () => { throw failure("beichen.operation_busy"); });
    const mounting = h.mount(); await tick(); await h.advance(); await h.advance(); await mounting;
    assert.equal(h.calls.length, 3); assert.equal(h.win.app.querySelector("table"), null);
    assert.match(h.win.app.textContent, /手动刷新/);
    assert.equal(h.win.app.querySelector('[role="alert"]'), null);
    assert.equal(h.timers.size, 0);
  } finally { h.close(); }
});

test("same-view notebook reads share a single in-flight guarded request", async () => {
  const h = fixture();
  try {
    let finish;
    h.setRead(() => new Promise(resolve => { finish = resolve; }));
    const read = h.reader(), first = read(), second = read();
    assert.equal(first, second); await tick();
    assert.equal(h.calls.length, 1); assert.equal(h.guardCalls(), 1);
    finish(plain(snapshot));
    assert.deepEqual(plain(await first), snapshot); await second;
    assert.equal(h.timers.size, 0);
  } finally { h.close(); }
});

test("scope, view and page invalidation cancel notebook backoff without another request", async () => {
  for (const invalidate of [
    h => h.changeScope({ ...scope, person_id: "other-owner" }),
    h => h.changeScope({ ...scope, personal_workspace_id: "other-workspace" }),
    h => h.changeScope({ ...scope, identity_epoch: 2 }),
    h => h.changeScope({ ...scope, worker_generation: 2 }),
    h => h.leave(), h => h.win.dispatchEvent(new h.win.Event("pagehide")),
  ]) {
    const h = fixture();
    try {
      h.setRead(async () => { throw failure("beichen.operation_busy"); });
      const reading = h.reader()(), rejected = assert.rejects(reading, error => error.name === "AbortError");
      await tick(); invalidate(h); await rejected;
      assert.equal(h.calls.length, 1); assert.equal(h.timers.size, 0);
    } finally { h.close(); }
  }
});

test("new-scope notebook reads never join or get cleared by an obsolete in-flight read", async () => {
  const h = fixture();
  try {
    const finishes = [];
    h.setRead(() => new Promise(resolve => finishes.push(resolve)));
    const read = h.reader(), previous = read();
    const rejected = assert.rejects(previous, error => error.name === "AbortError");
    await tick(); h.changeScope({ ...scope, worker_generation: 2 });
    const current = read(); await tick();
    assert.equal(h.calls.length, 2); assert.notEqual(previous, current);
    finishes[0](plain(snapshot)); await rejected;
    assert.equal(read(), current, "the old completion must not clear the new single-flight read");
    finishes[1](plain(snapshot)); await current;
    assert.equal(h.calls.length, 2); assert.equal(h.timers.size, 0);
  } finally { h.close(); }
});

test("late notebook data never replaces a newer view or scope", async () => {
  for (const leave of [false, true]) {
    const h = fixture();
    try {
      let finish;
      h.setRead(() => new Promise(resolve => { finish = resolve; }));
      const mounting = h.mount(); await tick();
      if (leave) h.leave(); else h.changeScope({ ...scope, worker_generation: 2 });
      h.win.app.innerHTML = "<h2>new scope view</h2>";
      finish(plain(snapshot)); await mounting;
      assert.equal(h.win.app.textContent, "new scope view");
      assert.equal(h.calls.length, 1); assert.equal(h.timers.size, 0);
    } finally { h.close(); }
  }
});

test("only exact notebook busy failures are retried, not other errors or settings actions", async () => {
  for (const code of ["beichen.not_ready", "beichen.request_timed_out", "beichen.identity_owner_mismatch", "xingshi.formal.notebook_read_failed", "beichen.operation_busy.private"]) {
    const h = fixture();
    try {
      h.setRead(async () => { throw failure(code); });
      await assert.rejects(h.reader()(), error => error.code === code);
      assert.equal(h.calls.length, 1); assert.equal(h.timers.size, 0);
    } finally { h.close(); }
  }
  for (const [action, payload] of [["prompt_read", { section: "notebook", source: "configuration" }], ["work_mode_read", {}]]) {
    const h = fixture();
    try {
      await assert.rejects(h.win.testSettingsHostRequest(action, payload), error => error.code === "beichen.operation_busy");
      assert.equal(h.calls.length, 1); assert.equal(h.timers.size, 0);
    } finally { h.close(); }
  }
});

test("failed notebook saves preserve the original draft and never replay a submission", async () => {
  for (const code of ["beichen.operation_busy", "xingshi.formal.notebook_save_failed"]) {
    const h = fixture();
    try {
      await h.mount(); await h.win.app.querySelector('[data-note-open="2"]').onclick();
      const content = h.win.document.querySelector("[data-note-content]");
      content.value = "unsaved synthetic draft"; content.dispatchEvent(new h.win.Event("input", { bubbles: true }));
      const authorization = { password: "synthetic-only-password" };
      h.win.requestProtectedSave = async () => authorization;
      h.setSave(async () => { throw failure(code); });
      const save = h.win.document.querySelector("[data-note-save]");
      await save.onclick(); await save.onclick();
      assert.equal(h.calls.filter(call => call.action === "notebook_save").length, 1);
      assert.equal(h.win.document.querySelector("[data-note-content]"), content);
      assert.equal(content.value, "unsaved synthetic draft"); assert.equal(save.disabled, true);
      const message = h.win.document.querySelector("[data-note-state]").textContent;
      assert.match(message, /提交结果未确认.*不会自动重复保存/);
      assert.doesNotMatch(message, /beichen\.|xingshi\.|synthetic-only-password/);
      if (code.endsWith("save_failed")) assert.match(message, /当前输入已保留.*不要重复提交/);
      assert.equal(authorization.password, ""); assert.equal(h.timers.size, 0); assert.equal(h.networkCalls(), 0);
    } finally { h.close(); }
  }
});

test("notebook summaries reuse localized time formatting without changing read or detail data", async () => {
  const h = fixture(), stamp = "2026-11-05T05:38:50.556323+00:00", data = plain(snapshot);
  data.rows[2].modified_at = stamp; data.prompt.created_at = stamp;
  try {
    h.setRead(async () => data); await h.mount();
    const cells = h.win.app.querySelectorAll("td.xingshiRecordTime"), formatted = h.win.xingshiManualTimestamp(Date.parse(stamp));
    assert.equal(cells.length, 6); assert.equal(cells[2].textContent, formatted);
    assert.equal(cells[2].title, stamp); assert.equal(cells[0].textContent, "未记录");
    assert.equal(h.win.app.querySelector(".xingshiPromptMetadata dd").textContent, formatted);
    assert.equal(h.win.app.querySelectorAll(".xingshiRecordActions > button[data-note-open]").length, 6);
    for (const invalid of [null, undefined, "not-a-date", -1, 0, Number.MAX_SAFE_INTEGER])
      assert.equal(h.win.xingshiTableTimestamp(invalid), "未记录");
    assert.equal(h.win.xingshiTableTimestamp(Date.parse(stamp)), formatted);
    assert.equal(h.calls.length, 1); assert.equal(h.calls[0].action, "notebook_read");
    await h.win.app.querySelector('[data-note-open="2"]').onclick();
    assert.equal(h.win.document.querySelector("[data-note-content]").value, data.rows[2].content);
    assert.equal(data.rows[2].modified_at, stamp); assert.equal(h.networkCalls(), 0);
  } finally { h.close(); }
});

test("notebook table keeps one-line actions and timestamps within its narrow scroll area", {
  skip: !process.env.YICHEN_PLAYWRIGHT_PACKAGE && "optional existing Playwright package not supplied",
}, async () => {
  const h = fixture(), stamp = "2026-11-05T05:38:50.556323+00:00", data = plain(snapshot);
  const labels = ["当前内在状态", "想法与愿望", "临时备忘笔记", "自我反思改进参考", "兴趣和安排", "情绪校准"];
  data.rows.forEach((row, index) => { row.display_name = labels[index]; row.modified_at = stamp; row.content = "Synthetic summary ".repeat(16); });
  let browser;
  try {
    h.setRead(async () => data); await h.mount();
    const styles = ["shell.css", "canvas.css", "components.css", "xingshi.css", "chat.css", "governance.css", "table-fields.css",
      "responsive.css", "v3.css", "standard-guidance.css", "xingshi-manual.css", "memes.css", "avatar-crop.css", "settings-foundation.css", "settings-content.css"].map(source).join("\n");
    const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE);
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_TEST_BROWSER_EXECUTABLE ? { executablePath: process.env.YICHEN_TEST_BROWSER_EXECUTABLE } : { channel: "msedge" }), args: ["--disable-background-networking", "--no-first-run"] });
    const context = await browser.newContext(), requests = [];
    await context.route("**/*", route => { requests.push(route.request().resourceType()); return route.abort(); });
    const page = await context.newPage(), metrics = [];
    const artifact = process.env.YICHEN_NOTEBOOK_LAYOUT_ARTIFACT_DIR;
    if (artifact) mkdirSync(artifact, { recursive: true });
    for (const width of [1280, 768, 360]) {
      await page.setViewportSize({ width, height: 900 });
      await page.setContent('<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'"><style>' + styles
        + '</style><body class="v3-shell settings-standard" data-embedded="true"><main><div class="v3PageFrame settings-layout"><aside class="v3Directory settings-sidebar"><button class="settings-directory-toggle">笔记</button><nav class="settings-nav"><a class="settings-nav-item" aria-current="page">笔记</a></nav></aside><div id="app" class="v3PageContent settings-page">'
        + h.win.app.innerHTML + '</div></div></main></body>');
      const measured = await page.evaluate(() => {
        const scroll = document.querySelector(".settings-table-scroll"), buttons = [...document.querySelectorAll("[data-note-open]")];
        const box = element => { const r = element.getBoundingClientRect(); return { left: r.left, right: r.right, width: r.width, height: r.height }; };
        const oneLine = element => { const range = document.createRange(); range.selectNodeContents(element); return range.getClientRects().length === 1; };
        const actions = buttons.map(button => ({ ...box(button), one_line: oneLine(button), cell: box(button.closest("td")), white_space: getComputedStyle(button).whiteSpace }));
        const times = [...document.querySelectorAll("td.xingshiRecordTime")].map(cell => ({ one_line: oneLine(cell), fits: cell.scrollWidth <= cell.clientWidth }));
        scroll.scrollLeft = scroll.scrollWidth;
        const scrolled = buttons.map(button => ({ ...box(button), scroll: box(scroll) }));
        return { width: innerWidth, page_overflow: document.documentElement.scrollWidth > innerWidth,
          scroll_width: scroll.clientWidth, content_width: scroll.scrollWidth, actions, times, scrolled };
      });
      assert.equal(measured.page_overflow, false, JSON.stringify(measured));
      assert.equal(measured.actions.length, 6);
      for (const action of measured.actions) {
        assert.equal(action.one_line, true); assert.equal(action.white_space, "nowrap");
        assert.equal(action.width, 48); assert.equal(action.height, 32);
        assert.ok(action.left >= action.cell.left && action.right <= action.cell.right);
      }
      assert.ok(measured.times.every(time => time.one_line && time.fits));
      for (const action of measured.scrolled) assert.ok(action.left >= action.scroll.left && action.right <= action.scroll.right);
      if (width === 360) assert.ok(measured.content_width > measured.scroll_width, "narrow overflow belongs inside the table wrapper");
      metrics.push(measured);
      if (artifact) await page.screenshot({ path: join(artifact, `notebook-${width}.png`), fullPage: true });
    }
    assert.deepEqual(requests, []); assert.equal(h.calls.filter(call => call.action === "notebook_save").length, 0);
    if (artifact) writeFileSync(join(artifact, "metrics.json"), JSON.stringify(metrics, null, 2) + "\n");
  } finally { if (browser) await browser.close(); h.close(); }
});
