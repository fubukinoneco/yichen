import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { build } from "esbuild";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import test from "node:test";

const assets = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const parent = "http://tauri.localhost";
const origin = "http://127.0.0.1:41253";
const token = "a".repeat(64);
const require = createRequire(import.meta.url);
const packagePath = process.env.YICHEN_PLAYWRIGHT_PACKAGE;
const executablePath = process.env.YICHEN_TEST_BROWSER_EXECUTABLE;
const screenshotDir = process.env.YICHEN_NATIVE_SETTINGS_ARTIFACT_DIR;

function interpolate(text, replacements) {
  return text.replace(/\{\{([A-Z_]+)\}\}/g, (original, name) => replacements[name] ?? original);
}

async function productionPage() {
  const loader = await readFile(new URL("../../core/beichen_hub/native_frontend.py", import.meta.url), "utf8");
  const resources = loader.split("def _load_page_template()")[1].split("XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION")[0];
  const read = name => readFile(new URL(name, assets), "utf8");
  const bundle = async extension => (await Promise.all([...resources.matchAll(new RegExp(`"([a-z0-9-]+\\.${extension})"`, "g"))]
    .map(match => read(match[1])))).join("\n");
  const [template, scripts, styles] = await Promise.all([read("index.html"), bundle("js"), bundle("css")]);
  return (pathname, embedded = true) => interpolate(template, {
    NATIVE_UI_STYLES: styles,
    NATIVE_UI_SCRIPTS: interpolate(scripts, { PATH: pathname, EMBEDDED: String(embedded), ASSISTANT_NAME_JSON: '"Fixture"', ASSISTANT_AVATAR_ATTR_JSON: '""' }),
    TITLE: "Fixture settings", EMBEDDED: String(embedded), ASSISTANT_AVATAR_TAG: "", BRAND: "Fixture",
    SURFACE_LABEL: "", NAV_LABEL: "Fixture", NAVIGATION: '<a href="/settings">Settings</a>', FLOATING_CHAT: "",
  });
}

const scope = { person_id: "fixture", personal_workspace_id: "workspace", identity_epoch: 1, worker_generation: 1 };
const guideIds = ["beichen.sequence.authoring_guide", "beichen.hub.operating_guide", "yichen.framework.operating_guide"];
const skillIdentity = { origin: "material", ref_id: "user.tools.fixture", version: "exact-version" };
const skillPin = "b".repeat(64), memberHash = "c".repeat(64), resourceHash = "d".repeat(64);
const sequenceResources = {
  summary: { counts: { tools: 0, mcp: 0, skills: 1 } }, snapshot_hash: resourceHash,
  views: { tools: [], mcp: [], skills: [{ identity: skillIdentity, name: "Fixture Skill", description: "Exact version" }] },
  pages: Object.fromEntries(["tools", "mcp", "skills"].map(name => [name, { offset: 0, total: Number(name === "skills"), limit: 100, next_offset: null }])),
};
const skillDetail = { identity: skillIdentity, content_pin: skillPin,
  description: { name: "Fixture Skill", description: "Exact version", body: "# Body only" },
  files: [{ path: "references/very-long-file-title-that-wraps.md", ordinal: 0, size: 42, sha256: memberHash }],
  graph: { status: "absent", display_only: true },
};
const manualStatus = {
  kind: "overview", schema_version: 1, observed_at_unix_ms: 1, timezone_name: "Asia/Hong_Kong",
  tasks: ["daily_event", "daily_cognition_and_temporary_knowledge", "daily_relationship_and_organization",
    "weekly_journal", "monthly_journal", "yearly_journal", "monthly_backup"].map(task_kind => ({
    task_kind, period_key: "fixture", can_start: false, completed_this_period: false,
    disabled_reason: "worker_not_ready", last_completed_at_unix_ms: null, last_completed_cutoff_unix_ms: null,
  })),
};
const host = `<!doctype html><style>body{margin:0} iframe{display:block;width:100vw;height:100vh;border:0;color-scheme:dark}</style>
  <iframe name="settings" sandbox="allow-scripts allow-same-origin allow-forms allow-modals" src="${origin}/settings#access_token=${token}"></iframe>
  <script>
    const frame = document.querySelector('iframe'), target = ${JSON.stringify(origin)};
    window.send = message => frame.contentWindow.postMessage(message, target);
    window.documentLoads = 0;
    window.displayScope = ${JSON.stringify(scope)};
    window.formalReady = () => send({source:'yichen.desktop.xingshi_formal', version:1, ready:true, display_scope:window.displayScope});
    frame.addEventListener('load', () => {
      documentLoads++;
      formalReady();
      send({source:'yichen.desktop.beichen_settings', version:1, ready:true});
      if (!window.pauseTheme) send({source:'yichen.desktop.beichen_appearance', version:1, material:'default', scheme:'dark',
        colors:{content:'#30343a',contentText:'#eeeeee',toolbar:'#373b40',toolbarText:'#eeeeee',sidebar:'#34383c',sidebarText:'#eeeeee'}});
    });
    window.hostRequests = [];
    window.reply = (request, result) => send({source:request.source === 'yichen.beichen.settings' ? 'yichen.desktop.beichen_settings' : 'yichen.desktop.xingshi_formal', version:1, ok:true, request_id:request.request_id, result});
    addEventListener('message', event => {
      if (event.source !== frame.contentWindow || event.origin !== target || !event.data?.request_id) return;
      const request = event.data;
      hostRequests.push(request);
      if (request.action === 'work_mode_read') reply(request, {target_work_mode_id:1,persona:{work_modes:[{mode_id:1,title:'Fixture'}]}});
      if (request.action === 'external_access_status') reply(request, {schema_version:1, state:'available', runtime_generation:1, lifecycle_token:'fixture', observed_at_unix_ms:1, ...displayScope});
      if (request.action === 'prompt_read' && !window.holdPrompt) reply(request, {state:'available',content:'Fixture projection'});
      if (request.action === 'manual_status') reply(request, ${JSON.stringify(manualStatus)});
      if (request.action === 'settings_get') reply(request, {enabled:false, revision:1, timezone_name:'Asia/Hong_Kong'});
      if (request.action === 'health') reply(request, {worker_alive:false});
      if (request.action === 'graph_read' && !window.holdGraph) reply(request, {state:'unavailable',nodes:[],edges:[],reason:'Fixture graph'});
      if (request.action === 'sequence_monitoring') reply(request, { resources: [], caller_access: [], rules: {}, categories: {} });
      if (request.action === 'sequence_skill_reveal') reply(request, { opened: true });
    });
  </script>`;

const gate = () => { let release; const promise = new Promise(resolve => { release = resolve; }); return { promise, release }; };

async function withPage(viewport, run, { channelFixtures = [], prepare } = {}) {
  const { chromium } = require(packagePath ?? "playwright");
  const browser = await chromium.launch({ headless: true, ...(executablePath ? { executablePath } : { channel: "msedge" }) });
  const render = await productionPage();
  const page = await browser.newPage({ viewport });
  const requests = [], writes = [], holds = new Map(), failures = new Set(), replies = new Map(), errors = [];
  const channelWrites = [];
  let modelChannels = structuredClone(channelFixtures);
  let frameworkSettings = { revision: 1, join_connected_servers: false, group_require_trigger: false,
    meme_enabled: true, group_regex_triggers: [], tts_reply_policy: "voice_input_only" };
  page.on("pageerror", error => errors.push(error.message));
  const records = Array.from({ length: 20 }, (_, index) => ({ name: `Fixture event ${index}`, severity: "info" }));
  try {
    await page.route("**/*", async route => {
      const request = route.request(), url = new URL(request.url());
      if (url.origin === parent) return route.fulfill({ contentType: "text/html", body: host });
      if (url.origin !== origin) return route.abort();
      if (request.isNavigationRequest()) return route.fulfill({ contentType: "text/html", body: render(url.pathname, url.pathname !== "/standalone") });
      if (request.headers()["x-yichen-embed-token"] !== token) return route.abort();
      if (request.method() === "POST" && url.pathname === "/api/framework/settings") {
        const { expected_revision, ...candidate } = request.postDataJSON();
        writes.push({ expected_revision, candidate });
        await holds.get("POST /api/framework/settings")?.promise;
        frameworkSettings = { ...candidate, revision: expected_revision + 1 };
        return route.fulfill({ json: frameworkSettings });
      }
      if (request.method() === "POST" && url.pathname === "/api/llm/channels" && channelFixtures.length) {
        const body = request.postDataJSON();
        channelWrites.push(body);
        const { api_key, original_channel_id, ...candidate } = body;
        modelChannels = modelChannels.map(channel => channel.channel_id === original_channel_id ? {
          ...channel, ...candidate, api_key_present: Boolean(api_key) || channel.api_key_present,
        } : channel);
        return route.fulfill({ json: { channels: modelChannels } });
      }
      if (request.method() !== "GET") return route.abort();
      requests.push(url.pathname);
      await holds.get(url.pathname)?.promise;
      if (failures.has(url.pathname)) return route.fulfill({ status: 503, json: { error: "fixture.unavailable", message: "owner unavailable" } });
      if (replies.has(url.pathname)) return route.fulfill({ json: replies.get(url.pathname) });
      if (url.pathname === "/api/standard-guidance") {
        if (url.searchParams.get("operation") === "catalog") return route.fulfill({ json: {
          contract: "yichen.standard-guidance.catalog.v1", navigation_kind: "guide_navigation", read_only: true,
          roots: guideIds.map(guide_id => ({ guide_id, guide_name: guide_id, version: "1", purposes: [] })),
        } });
        const guide_id = url.searchParams.get("guide_id");
        return route.fulfill({ json: {
          guide_id, guide_name: guide_id, version: "1", definition_hash: "0".repeat(64), requested_locator: guide_id,
          locator_kind: "root", requested_purpose: null, purpose: "index", resolution: "index",
          included_nodes: ["index"], content: "Fixture guidance", complete: true, read_only: true,
        } });
      }
      const payload = {
        "/api/module01/activity": { runtime: { status: "ready", generation: 4, active_runs: 0 } },
        "/api/health": { hub: { status: "ready" }, frontend: { status: "ready" },
          ...(url.searchParams.get("include_desktop_work_mode") === "true" ? { desktop_work_mode: { mode_id: 1, title: "Fixture" } } : {}) },
        "/api/settings": {}, "/api/onebot/settings": {}, "/api/llm/channels": { channels: modelChannels },
        "/api/system_events": { records, total: records.length }, "/api/sequence/resources": sequenceResources,
        "/api/sequence/skill": skillDetail,
        "/api/framework/profile": { display_name: "Fixture framework" }, "/api/framework/settings": frameworkSettings,
      }[url.pathname] ?? {};
      return route.fulfill({ json: payload });
    });
    await prepare?.({ page, holds, failures, replies });
    await page.goto(parent);
    const frame = page.frame({ name: "settings" });
    await frame.locator("#app .v3OverviewPage").waitFor();
    await frame.locator('html[data-yichen-appearance-scheme="dark"]').waitFor();
    await run({ page, frame, requests, writes, channelWrites, holds, failures, replies, errors });
  } finally {
    for (const hold of holds.values()) hold.release();
    await browser.close();
  }
}

async function openDirectoryFold(frame, category) {
  const toggle = frame.locator(".settings-directory-toggle");
  if (await toggle.isVisible() && await toggle.getAttribute("aria-expanded") !== "true") await toggle.click();
  const fold = frame.locator(`[data-settings-directory-category="${category}"]`);
  if (!await fold.evaluate(node => node.open)) await fold.locator("summary").click();
}
async function selectDirectoryView(frame, category, view) {
  await openDirectoryFold(frame, category);
  await frame.locator(`[data-settings-view="${view}"]`).click();
}
async function captureSettingsPage(page, name) {
  if (screenshotDir) {
    await mkdir(screenshotDir, { recursive: true });
    await page.screenshot({ path: join(screenshotDir, name) });
  }
}
const options = { skip: !packagePath && !executablePath, timeout: 45_000 };
test("Beichen overview commits first and publishes each owner independently without replacing controls or leaking stale replies", options, async () => {
  const model = gate(), onebot = gate();
  await withPage({ width: 980, height: 720 }, async ({ page, frame, requests, holds, failures, replies, errors }) => {
    const overview = frame.locator(".v3OverviewPage");
    const fact = (label, value) => overview.locator(".v3Fact")
      .filter({ has: frame.getByText(label, { exact: true }) }).getByText(value, { exact: true });
    await fact("运行状态", "ready").waitFor({ timeout: 4_000 });
    assert.equal(await overview.locator(".v3StatusCard").count(), 5);
    await fact("当前工作状态", "1 · Fixture").waitFor({ timeout: 4_000 });
    for (const label of ["默认模型", "QQ / OneBot"])
      assert.equal(await fact(label, "读取中…").isVisible(), true);
    assert.equal(await overview.locator(".v3StatusCards").getAttribute("aria-busy"), "true");
    const refresh = overview.getByRole("button", { name: "刷新", exact: true });
    await refresh.click();
    const sameControl = overview.getByRole("link", { name: /基本信息面板/u });
    await sameControl.focus();

    failures.add("/api/settings");
    model.release();
    await fact("默认模型", "未报告").waitFor({ timeout: 4_000 });
    assert.match(await overview.getByRole("alert").textContent(), /模型设置/u);
    onebot.release();
    await fact("QQ 已连接客户端", "0").waitFor({ timeout: 4_000 });
    await overview.locator('.v3StatusCards[aria-busy="false"]').waitFor({ timeout: 4_000 });
    assert.equal(await sameControl.evaluate(node => node === document.activeElement), true);
    for (const path of ["/api/health", "/api/settings", "/api/onebot/settings"])
      assert.equal(requests.filter(request => request === path).length, 1, "an in-flight refresh must reuse the current read");
    assert.equal(requests.includes("/api/module01/activity"), false);

    failures.delete("/api/settings");
    replies.set("/api/health", { hub: { status: "ready" }, desktop_work_mode: { mode_id: 2, title: "New mode" } });
    await refresh.click();
    await fact("当前工作状态", "2 · New mode").waitFor({ timeout: 4_000 });
    await overview.locator('.v3StatusCards[aria-busy="false"]').waitFor({ timeout: 4_000 });
    assert.equal(await overview.getByRole("alert").count(), 0);
    assert.equal(await page.evaluate(() => hostRequests.some(request => request.action === "work_mode_read")), false);

    const refreshModel = gate();
    holds.set("/api/settings", refreshModel);
    await refresh.click();
    await overview.locator('.v3StatusCards[aria-busy="true"]').waitFor({ timeout: 4_000 });
    await frame.locator('[data-settings-view="basic-errors"]').click();
    await frame.locator("#app #errorFilter").waitFor({ timeout: 4_000 });
    refreshModel.release();
    assert.equal(await overview.count(), 0, "old overview completion must not replace the active page");
    assert.deepEqual(errors, []);
  }, { prepare: async ({ holds, replies }) => {
    holds.set("/api/settings", model);
    holds.set("/api/onebot/settings", onebot);
    replies.set("/api/onebot/settings", { onebot_server: { status: "ready", connected_clients: 0 } });
  } });
});

test("high-frequency Beichen settings switches preserve the themed document and reset only committed page scroll", options, async () => {
  await withPage({ width: 900, height: 620 }, async ({ page, frame, holds, errors }) => {
    await captureSettingsPage(page, "beichen-wide-status.png");
    await frame.locator('[data-settings-view="basic-errors"]').click();
    await frame.locator("#app #errorFilter").waitFor();
    const before = await frame.evaluate(() => {
      const app = document.querySelector("#app"), rail = document.querySelector(".v3Directory");
      app.scrollTop = 350;
      window.settingsProbe = { app, rail, shell: document.querySelector(".v3PageFrame") };
      return { scroll: app.scrollTop, top: app.getBoundingClientRect().top, left: app.getBoundingClientRect().left };
    });
    assert.ok(before.scroll > 0, JSON.stringify(before));
    const slow = gate();
    holds.set("/api/sequence/resources", slow);
    await selectDirectoryView(frame, "sequence", "sequence-home");
    const waiting = await frame.evaluate(() => ({
      shellRetained: window.settingsProbe?.shell === document.querySelector(".v3PageFrame"),
      appRetained: window.settingsProbe?.app === document.querySelector("#app"),
      themed: document.documentElement.dataset.yichenAppearanceScheme,
      scroll: document.querySelector("#app").scrollTop,
      top: document.querySelector("#app").getBoundingClientRect().top,
      left: document.querySelector("#app").getBoundingClientRect().left,
    }));
    assert.deepEqual(waiting, { shellRetained: true, appRetained: true, themed: "dark", ...before });
    slow.release();
    await frame.locator("#sequenceCategories").waitFor();
    await frame.locator("#sequencePrompt").waitFor();
    assert.equal(await page.evaluate(() => documentLoads), 1);
    assert.equal(await frame.evaluate(() => document.querySelector("#app").scrollTop + window.scrollY), 0);
    assert.equal(await frame.locator("#app").evaluate(app => app.getBoundingClientRect().left), before.left);
    await selectDirectoryView(frame, "xingshi", "xingshi-overview");
    await frame.locator("#app .xingshiManualPage").waitFor();
    await frame.locator('[data-settings-view="xingshi-canvas"]').click();
    await frame.getByText("Fixture graph", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => documentLoads), 1);
    assert.deepEqual(errors, []);
  });
});

test("Beichen directory keeps independent folds and scroll across document boundaries", options, async () => {
  await withPage({ width: 980, height: 620 }, async ({ page, frame, errors }) => {
    const nav = frame.locator(".settings-nav");
    const fold = (category) => nav.locator(`[data-settings-directory-category="${category}"]`);
    const readFolds = () => nav.locator("details").evaluateAll(nodes =>
      Object.fromEntries(nodes.map(node => [node.dataset.settingsDirectoryCategory, node.open])));
    await fold("forge").locator("summary").press("Enter");
    await fold("sequence").locator("summary").click();
    await fold("xingshi").locator("summary").click();
    await fold("basic").locator("summary").click();
    const expected = await readFolds();
    assert.equal(expected.basic, false);
    assert.equal(expected.forge && expected.sequence && expected.xingshi, true);
    const choose = async view => {
      const link = nav.locator(`[data-settings-view="${view}"]`);
      await link.click();
      await frame.locator(`[data-settings-view="${view}"][aria-current="page"]`).waitFor({ state: "attached" });
    };
    await choose("persona-main");
    await choose("persona-runtime");
    assert.equal(await page.evaluate(() => documentLoads), 1, "same-document sibling navigation must not tear down the rail");
    assert.deepEqual(await readFolds(), expected);
    const scroll = await nav.evaluate(node => { node.scrollTop = 160; return node.scrollTop; });
    assert.ok(scroll > 0);
    await choose("persona-memes");
    await page.waitForFunction(() => documentLoads === 2);
    assert.deepEqual(await readFolds(), expected, "a required document reload must not collapse other sections");
    assert.equal(await nav.evaluate(node => node.scrollTop), scroll);
    await choose("model-home");
    await page.waitForFunction(() => documentLoads === 3);
    assert.deepEqual(await readFolds(), expected);
    const layout = await nav.evaluate(node => {
      const section = node.querySelector('[data-settings-directory-category="forge"]');
      const label = section.querySelector("[data-settings-view] > span");
      const summary = section.querySelector("summary");
      return { inset: label.getBoundingClientRect().left - summary.getBoundingClientRect().left,
        scroll: node.scrollWidth - node.clientWidth };
    });
    assert.ok(layout.inset >= 40 && layout.scroll <= 1, JSON.stringify(layout));
    await captureSettingsPage(page, "beichen-directory-preserved.png");
    assert.deepEqual(errors, []);
  });
});

test("Skill tabs reuse one exact version, keep contents contained and send an ordinal-only reveal", options, async () => {
  for (const width of [960, 410]) {
    await withPage({ width, height: 690 }, async ({ page, frame, requests, errors }) => {
      await selectDirectoryView(frame, "sequence", "sequence-canvas");
      await frame.getByRole("button", { name: /Fixture Skill/ }).click();
      const pane = frame.locator("#sequenceDetailBody");
      await pane.getByText("# Body only", { exact: true }).waitFor();
      await pane.getByRole("button", { name: "流程图" }).click();
      await pane.getByText("此 Skill 未附流程图", { exact: true }).waitFor();
      await pane.getByRole("button", { name: "文件" }).click();
      await pane.getByText(skillDetail.files[0].path, { exact: true }).waitFor();
      await captureSettingsPage(page, `sequence-skill-files-${width}.png`);
      await pane.getByRole("button", { name: /^定位/ }).click();
      await pane.getByText("已在文件资源管理器定位", { exact: true }).waitFor();
      const calls = await page.evaluate(() => hostRequests.filter(r => r.action === "sequence_skill_reveal"));
      assert.deepEqual(calls.map(call => call.payload), [{ identity: skillIdentity, content_pin: skillPin, ordinal: 0, sha256: memberHash }]);
      await pane.getByRole("button", { name: "描述" }).click();
      await pane.getByText("# Body only", { exact: true }).waitFor();
      assert.equal(requests.filter(path => path === "/api/sequence/skill").length, 1);
      assert.equal(requests.filter(path => path === "/api/sequence").length, 0);
      assert.deepEqual(errors, []);
    });
  }
});

test("narrow directories stay out of flow; sibling reads coalesce without caching failures", options, async () => {
  await withPage({ width: 560, height: 620 }, async ({ page, frame, requests, holds, failures, errors }) => {
    const toggle = frame.locator(".v3DirectoryToggle"), content = frame.locator("#app");
    const before = await content.boundingBox();
    await toggle.click();
    assert.equal((await content.boundingBox()).y, before.y);
    await toggle.press("Escape");
    assert.equal(await toggle.getAttribute("aria-expanded"), "false");

    // Expand the Forge group without replacing the single directory or current page.
    await openDirectoryFold(frame, "forge");
    await frame.locator('[data-settings-view="model-chat"]').waitFor();
    await captureSettingsPage(page, "beichen-narrow-directory.png");
    const channels = "/api/llm/channels", slow = gate();
    holds.set(channels, slow);
    await frame.locator('[data-settings-view="model-chat"]').click();
    await frame.waitForFunction(() => new URL(location.href).searchParams.get("v3") === "model-chat");
    assert.equal(await toggle.getAttribute("aria-expanded"), "false");
    await toggle.click();
    await frame.locator('[data-settings-view="model-vision"]').click();
    await frame.waitForFunction(() => new URL(location.href).searchParams.get("v3") === "model-vision");
    failures.add(channels);
    slow.release();
    await frame.locator("#app [role=alert]").waitFor();
    assert.match(await frame.locator("#app [role=alert]").textContent(), /owner unavailable/);
    assert.equal(requests.filter(url => url === channels).length, 1);
    failures.delete(channels);
    await frame.locator("[data-settings-retry]").click();
    await frame.locator("#app .v3ModelPage").waitFor();
    assert.equal(await frame.locator("#app").getAttribute("aria-label"), "视觉渠道");
    await captureSettingsPage(page, "beichen-narrow-model.png");
    assert.equal(requests.filter(url => url === channels).length, 2);
    assert.equal(await page.evaluate(() => documentLoads), 1);
    assert.deepEqual(errors, []);
  });
});

test("Forge chat channel saves model window and structured output without opening advanced JSON", options, async () => {
  const channel = { channel_id: "fixture-chat", provider_id: "openai", adapter: "openai", channel_role: "chat",
    enabled: true, base_url: "https://models.invalid/v1", auth_kind: "bearer", max_concurrent: 1, headers: {},
    api_key_present: true, credential_ref_present: false, options: { api_variant: "responses", context_window: 384_000 },
    models: [{ model_id: "model-one", provider_model: "gpt-6-astra", operations: ["chat"],
      capabilities: ["tool_calling"], default_parameters: {} }] };
  await withPage({ width: 560, height: 720 }, async ({ page, frame, channelWrites, requests, errors }) => {
    await selectDirectoryView(frame, "forge", "model-chat");
    const row = frame.locator("#roleChannelModels .modelRow");
    const window = row.getByRole("textbox", { name: "上下文窗口（token）", exact: true });
    const structured = row.getByRole("checkbox", { name: /^支持结构化输出/u });
    assert.equal(await window.inputValue(), "");
    assert.match(await row.locator(".modelWindowHint").textContent(), /384,000 token/u);
    assert.equal(await structured.isChecked(), false, "model name alone does not declare structured output support");
    assert.equal(await frame.locator("#optionsJson").isVisible(), false);
    await window.fill("512000");
    await structured.check();
    await frame.getByRole("button", { name: "保存并热重载", exact: true }).click();
    await frame.getByText("渠道已保存、热重载并回读确认", { exact: true }).waitFor();
    assert.equal(channelWrites.length, 1);
    assert.deepEqual(channelWrites[0].options, { ...channel.options, model_context_window_tokens: { "model-one": 512_000 } });
    assert.deepEqual(channelWrites[0].models, [{ ...channel.models[0], capabilities: ["tool_calling", "structured_output"] }]);
    assert.equal(await window.inputValue(), "512000");
    assert.equal(await structured.isChecked(), true);
    assert.equal(requests.filter(path => path === "/api/llm/channels").length, 2);
    await row.scrollIntoViewIfNeeded();
    await captureSettingsPage(page, "beichen-forge-chat-window.png");
    assert.deepEqual(errors, []);
  }, { channelFixtures: [channel] });
});

test("late host results are discarded after navigation and after display scope is revoked", options, async () => {
  await withPage({ width: 1100, height: 740 }, async ({ page, frame, errors }) => {
    await page.evaluate(() => { window.holdPrompt = true; window.holdGraph = true; });
    await selectDirectoryView(frame, "sequence", "sequence-home");
    await page.waitForFunction(() => hostRequests.some(r => r.action === "prompt_read"));
    await selectDirectoryView(frame, "xingshi", "xingshi-overview");
    await frame.locator("#app .xingshiManualPage").waitFor();
    await page.evaluate(() => reply(hostRequests.find(r => r.action === "prompt_read"), { state: "available", content: "Retired prompt" }));
    await frame.waitForFunction(() => beichenSettingsPending.size === 0);
    assert.equal(await frame.getByText("Retired prompt", { exact: true }).count(), 0);
    await frame.locator('[data-settings-view="xingshi-canvas"]').click();
    await page.waitForFunction(() => hostRequests.some(r => r.action === "graph_read"));
    await page.evaluate(() => { displayScope = { ...displayScope, worker_generation: 2 }; formalReady(); });
    await frame.locator("#app [role=alert]").waitFor();
    await page.evaluate(() => reply(hostRequests.find(r => r.action === "graph_read"), { state: "unavailable", nodes: [], edges: [], reason: "Retired graph" }));
    await frame.waitForFunction(() => xingshiFormalPending.size === 0);
    await selectDirectoryView(frame, "basic", "basic-status");
    assert.match(await frame.locator("#app [role=alert]").textContent(), /后台实例已变更/);
    assert.equal(await frame.getByText("Retired graph", { exact: true }).count(), 0);
    assert.equal(await frame.locator("#app").getAttribute("aria-busy"), null);
    assert.equal(await page.evaluate(() => documentLoads), 1);
    assert.deepEqual(errors, []);
  });
});

test("explicit guide deep links keep their query, document boundary and chrome before appearance arrives", options, async () => {
  await withPage({ width: 1100, height: 740 }, async ({ page, frame, errors }) => {
    await selectDirectoryView(frame, "sequence", "sequence-home");
    const link = frame.locator(".standardGuidanceEntry").first();
    await link.waitFor();
    await page.emulateMedia({ colorScheme: "light" });
    await page.evaluate(() => { window.pauseTheme = true; });
    await link.click();
    await frame.getByText("Fixture guidance", { exact: true }).waitFor();
    const url = new URL(frame.url());
    assert.equal(url.searchParams.get("v3"), "sequence-canvas");
    assert.equal(url.searchParams.get("guide"), guideIds[0]);
    assert.equal(await page.evaluate(() => documentLoads), 2);
    assert.equal(await frame.evaluate(() => matchMedia("(prefers-color-scheme: light)").matches), true);
    assert.equal(await frame.locator("html").getAttribute("data-yichen-appearance-scheme"), null);
    assert.equal(await frame.locator("html").getAttribute("data-yichen-settings-scheme-hint"), "dark");
    assert.equal(await frame.locator("html").evaluate(root => getComputedStyle(root).backgroundColor), "rgb(37, 40, 44)");
    const geometry = async () => frame.evaluate(() => [".settings-sidebar", "#app"].map(selector => {
      const { x, y, width } = document.querySelector(selector).getBoundingClientRect();
      return [x, y, width];
    }));
    const beforeAppearance = await geometry();
    await page.evaluate(() => send({ source: "yichen.desktop.beichen_appearance", version: 1, material: "default", scheme: "dark",
      colors: { content: "#30343a", contentText: "#eeeeee", toolbar: "#373b40", toolbarText: "#eeeeee", sidebar: "#34383c", sidebarText: "#eeeeee" } }));
    await frame.locator('html[data-yichen-appearance-scheme="dark"]').waitFor();
    assert.deepEqual(await geometry(), beforeAppearance);

    const otherToken = "b".repeat(64);
    await page.evaluate(src => { document.querySelector("iframe").src = src; }, `${origin}/settings#access_token=${otherToken}&settings_scheme=dark`);
    await frame.locator('html[data-yichen-settings-scheme-hint="light"]').waitFor();
    assert.equal(await frame.locator("html").evaluate(root => getComputedStyle(root).backgroundColor), "rgb(255, 255, 255)");

    await page.addInitScript(({ origin, token }) => {
      if (location.origin === origin) sessionStorage.setItem("yichen_access_token", token);
    }, { origin, token });
    await page.goto(`${origin}/standalone#access_token=${token}&settings_scheme=dark`);
    assert.equal(await page.locator("html").getAttribute("data-yichen-settings-scheme-hint"), null);
    assert.deepEqual(errors, []);
  });
});

test("production iframe probes are read-only, scope bound, and distinguish a draft from pending save", options, async () => {
  await withPage({ width: 1280, height: 800 }, async ({ page, frame, writes, holds, errors }) => {
    const client = await build({
      entryPoints: [fileURLToPath(new URL("../../apps/yichen-desktop-ui/src/components/settings/beichen/settings-leave-client.ts", import.meta.url))],
      bundle: true, write: false, format: "iife", globalName: "FixtureLeaveClient",
    });
    await page.addScriptTag({ content: client.outputFiles[0].text });
    await page.evaluate(({ origin, scope }) => {
      const frame = document.querySelector("iframe");
      window.fixtureLeave = FixtureLeaveClient.createBeichenSettingsLeaveClient(window, frame, origin, scope, 500);
      window.invalidLeave = FixtureLeaveClient.createBeichenSettingsLeaveClient(window, frame, origin, { ...scope, person_id: "other-owner" }, 500);
    }, { origin, scope });

    await selectDirectoryView(frame, "external", "external-framework");
    const regex = frame.locator("#frameworkRegex");
    await regex.waitFor();
    assert.equal(await frame.locator("#app > .pageShell > header h2").count(), 0);
    assert.equal((await page.evaluate(() => fixtureLeave.read())).state, "clean");
    assert.equal(await page.evaluate(() => invalidLeave.read()), null);

    await regex.fill("unsaved-fixture");
    const dirty = await page.evaluate(() => fixtureLeave.read());
    assert.equal(dirty.state, "dirty");
    assert.equal(await regex.inputValue(), "unsaved-fixture");
    assert.deepEqual(writes, [], "inspection cannot save or discard");

    const slow = gate();
    holds.set("POST /api/framework/settings", slow);
    await frame.locator("#frameworkSave").click();
    assert.equal((await page.evaluate(expected => fixtureLeave.read(expected), dirty)).state, "blocked");
    assert.equal(await regex.inputValue(), "unsaved-fixture");
    slow.release();
    await frame.getByText("已保存并回读确认", { exact: true }).waitFor();
    assert.equal((await page.evaluate(expected => fixtureLeave.read(expected), dirty)).state, "clean");
    assert.equal(writes.length, 1, "a probe cannot repeat the original submission");

    await selectDirectoryView(frame, "basic", "basic-status");
    await frame.locator("#app .v3OverviewPage").waitFor();
    assert.equal(await page.evaluate(expected => fixtureLeave.read(expected), dirty), null);
    await page.evaluate(() => {
      displayScope = { ...displayScope, worker_generation: 2 };
      formalReady();
    });
    await frame.locator("#app [role=alert]").waitFor();
    assert.equal(await page.evaluate(() => fixtureLeave.read()), null);
    await page.evaluate(() => { fixtureLeave.dispose(); invalidLeave.dispose(); });
    assert.deepEqual(errors, []);
  });
});
