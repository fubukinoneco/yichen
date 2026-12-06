import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const source = name => readFileSync(new URL("../../core/beichen_hub/native_ui/" + name, import.meta.url), "utf8");
const plain = value => JSON.parse(JSON.stringify(value));
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};
const tick = () => new Promise(resolve => setImmediate(resolve));

function harness(view, scripts, api) {
  const dom = new JSDOM('<!doctype html><main id="app"></main>', {
    url: "https://native-settings.invalid/channels?v3=" + view, runScripts: "outside-only",
  });
  const win = dom.window, guards = [], cleanups = [], pagers = new Map();
  let current = true;
  Object.assign(win, {
    app: win.document.querySelector("#app"), byId: id => win.document.getElementById(id),
    v3View: view, embedded: false, DEFAULT_PAGE_SIZE: 20,
    api, jsonBody: body => plain(body),
    escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, char => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    })[char]),
    routeValue: route => JSON.stringify([route.channel_id, route.model_id]),
    parseRouteValue: JSON.parse, routeLabel: route => route.model_id,
    mountV3PageFrame() {}, ensureV3RefreshToolbar() {},
    refreshToolbarMarkup: () => "<div></div>",
    createRefreshController: () => ({ bind() {} }),
    normalizePageState: (state, total) => ({
      ...state, pageCount: Math.max(1, Math.ceil(total / state.pageSize)), total,
    }),
    renderPager: (host, state, total, onChange) => pagers.set(host.id, { state, total, onChange }),
    memeIcon: () => "",
    captureSettingsView: () => ({
      isCurrent: () => current,
      onCleanup: cleanup => cleanups.push(cleanup),
      onBeforeLeave: guard => guards.push(guard),
    }),
  });
  win.confirm = () => true;
  win.HTMLDialogElement.prototype.showModal ??= function () { this.open = true; };
  win.HTMLDialogElement.prototype.close ??= function () { this.open = false; };
  for (const script of scripts) win.eval(source(script));
  const byId = id => { const element = win.document.getElementById(id); assert.ok(element, id); return element; };
  return {
    win, byId, pagers,
    input(id, value) { const element = byId(id); element.value = value; element.dispatchEvent(new win.Event("input", { bubbles: true })); },
    click: id => byId(id).onclick(),
    guardKinds: () => guards.map(guard => guard()?.kind).filter(Boolean),
    leave() { current = false; for (const cleanup of cleanups) cleanup(); },
    close() { dom.window.close(); },
  };
}

function modelHarness(view = "model-home", { channelOverrides, saveChannel, readChannel, ocrChannels, existing = true } = {}) {
  let channel = {
    channel_id: "saved-chat", provider_id: "openai", adapter: "openai", channel_role: "chat", enabled: true,
    base_url: "https://models.invalid/v1", auth_kind: "bearer", api_key_present: true, credential_ref_present: false,
    max_concurrent: 1, headers: {}, options: { api_variant: "responses" },
    models: [{ model_id: "m1", provider_model: "model-one", operations: ["chat"], capabilities: [], default_parameters: {} }],
    ...channelOverrides,
  };
  const template = { ...channel, enabled: false, models: [], api_key_present: false };
  const route = { channel_id: channel.channel_id, model_id: "m1", selectable: true, credential_ready: true };
  let module = { personality_model: { status: "ready", revision: 1, user_max_concurrency: 1, binding: route } };
  let settings = { roles: { primary_chat: route }, role_routes: { primary_chat: [route] }, selected: route };
  let ocrDefault = "pp";
  const calls = [];
  let pause = null, wroteChannel = false;
  const api = async (path, body) => {
    calls.push([path, body]);
    if (path === "/api/llm/channels") {
      if (body && saveChannel) {
        channel = saveChannel(plain(body), channel);
        existing = true;
        wroteChannel = true;
      }
      const observed = wroteChannel && !body && readChannel ? readChannel(plain(channel)) : channel;
      return { channels: existing ? [plain(observed)] : [], operations: ["chat"], templates: [plain(template)], ocr_channels: ocrChannels };
    }
    if (path === "/api/settings") {
      if (body) settings = { ...settings, roles: { ...settings.roles, ...body.roles } };
      return plain(settings);
    }
    if (path === "/api/llm/ocr/settings") {
      if (body) ocrDefault = body.model_id;
      return { ocr_channels: ocrChannels ?? [], default_model_id: ocrDefault };
    }
    if (path === "/api/module01/settings") {
      if (!body) return plain(module);
      if (pause) await pause.promise;
      module = { personality_model: {
        ...module.personality_model, revision: module.personality_model.revision + 1,
        binding: { enabled: true, channel_id: body.personality_model.channel_id, model_id: body.personality_model.model_id },
      } };
      return { settings: plain(module), receipt: { receipt_id: "test-only-receipt" } };
    }
    if (path === "/api/search/channels" && !body) return {
      schema_version: "2.0", revision: 0, primary: { beichen: "local_no_api", workbench: "local_no_api" },
      channels: [
        { channel_id: "local_no_api", enabled: true, default_limit: 5, request_timeout_seconds: 15, credential_present: false, availability: "available" },
        { channel_id: "deepseek_api", enabled: true, default_limit: 5, request_timeout_seconds: 15, credential_present: true, availability: "available" },
      ],
    };
    throw new Error("unexpected test API " + path);
  };
  const h = harness(view, ["model-connection.js", "model-local-speech.js", "model.js", "search-channels.js"], api);
  return { ...h, calls, pauseWrite: () => { pause = deferred(); return pause; }, mount: () => h.win.loadForgeChannels() };
}

function channelSaveProjection({ api_key, original_channel_id, ...submitted }, previous) {
  return {
    ...submitted,
    api_key_present: Boolean(api_key) || previous?.api_key_present === true,
    credential_ref_present: !api_key && previous?.credential_ref_present === true,
  };
}

test("generation pages register the correct operation on the existing Beichen channel endpoint without a paid probe", async () => {
  for (const [role, provider_id] of [["image_generation", "openai"], ["video_generation", "glm"]]) {
    const h = modelHarness(`model-${role}`, { existing: false,
      channelOverrides: { provider_id, adapter: provider_id, channel_role: role, options: {} },
      saveChannel: (body, previous) => ({
        ...channelSaveProjection(body, previous),
        options: provider_id === "openai" ? { api_variant: "openai_chat_completions" } : {},
      }),
    });
    try {
      await h.mount();
      assert.equal(h.win.document.getElementById("saveRole"), null);
      await h.click("roleNewChannel");
      h.input("newChannelName", "new-generation");
      await h.click("confirmNewChannel");
      h.input("apiKey", "fixture-generation-key");
      await h.click("addRoleChannelModel");
      const model = h.byId("roleChannelModels").querySelector(".modelRow");
      assert.equal(model.querySelector(".testModelConnection"), null);
      model.querySelector(".modelId").value = "generation-model";
      model.querySelector(".providerModel").value = "fixture-generation";
      await h.click("saveRoleChannel");
      const written = h.calls.find(([, body]) => body)?.[1];
      assert.equal(written.channel_role, role);
      assert.deepEqual(written.models[0].operations, [role]);
      assert.deepEqual(h.calls.map(([path, body]) => [path, Boolean(body)]),
        [["/api/llm/channels", false], ["/api/llm/channels", true], ["/api/llm/channels", false]]);
      assert.match(h.byId("roleChannelState").textContent, /回读确认/u, h.byId("roleChannelActionState").textContent);
    } finally { h.close(); }
  }
});

test("native OCR page displays only the verified registration projection and deferred state", async () => {
  const h = modelHarness("model-ocr", { ocrChannels: [
    { channel: { channel_role: "ocr", system_managed: true, models: [{ model_id: "pp", provider_model: "<OCR fixture>" }],
      options: { device: "CPU", model_presence: "verified" } }, routable: true, unavailable_reason: null },
    { channel: { channel_role: "ocr", system_managed: true, models: [{ model_id: "gpu", provider_model: "DeepSeek OCR fixture" }],
      options: { device: "GPU", model_presence: "not_checked" } }, routable: false, unavailable_reason: "deployment-deferred" },
  ] });
  try {
    await h.mount();
    await tick();
    assert.match(h.byId("routeState").textContent, /已登记 2 个渠道/u);
    const table = h.win.document.querySelector('table[aria-label="OCR 引擎渠道"]');
    assert.ok(table);
    assert.match(table.textContent, /<OCR fixture>/u);
    assert.match(table.textContent, /暂不部署/u);
    assert.equal(table.querySelector("ocr"), null);
    assert.equal(h.win.document.getElementById("roleNewChannel"), null);
    assert.equal(h.win.document.getElementById("apiKey"), null);
    const select = h.byId("beichenOcrDefault").querySelector("select");
    assert.equal(select.value, "pp");
    assert.equal(select.options[1].disabled, true);
    assert.deepEqual(h.calls, [["/api/llm/channels", undefined], ["/api/llm/ocr/settings", undefined]]);
  } finally { h.close(); }
});

test("Beichen model settings save the OCR selection to the same owner as the channel page", async () => {
  const rows = ["pp", "gpu"].map(model_id => ({
    channel: { channel_role: "ocr", system_managed: true, models: [{ model_id, provider_model: model_id }] }, routable: true,
  }));
  const h = modelHarness("model-home", { ocrChannels: rows });
  try {
    await h.mount();
    await tick();
    const host = h.byId("beichenOcrDefault");
    const select = host.querySelector("select");
    select.value = "gpu";
    select.onchange();
    assert.ok(h.guardKinds().includes("confirm"));
    await host.querySelector("button").onclick();
    assert.deepEqual(h.calls.filter(([path, body]) => path === "/api/llm/ocr/settings" && body),
      [["/api/llm/ocr/settings", { model_id: "gpu" }]]);
    assert.equal(h.guardKinds().length, 0);
    await h.mount();
    await tick();
    assert.equal(h.byId("beichenOcrDefault").querySelector("select").value, "gpu");
  } finally { h.close(); }
});

test("the first save of a new chat channel accepts the backend model capability default", async () => {
  const h = modelHarness("model-chat", {
    existing: false,
    saveChannel: body => ({
      ...channelSaveProjection(body),
      options: { api_variant: "responses" },
      models: body.models.map(model => ({ ...model, capabilities: ["tool_calling"] })),
    }),
  });
  try {
    await h.mount();
    await h.click("roleNewChannel");
    h.input("newChannelName", "new-chat");
    await h.click("confirmNewChannel");
    assert.equal(h.win.document.getElementById("deleteRoleChannel"), null);
    h.input("baseUrl", "https://api.openai.com/v1");
    h.input("optionsJson", "{}");
    h.input("apiKey", "fixture-key");
    await h.click("addRoleChannelModel");
    const model = h.byId("roleChannelModels").querySelector(".modelRow");
    model.querySelector(".modelId").value = "new-model";
    model.querySelector(".providerModel").value = "model-one";
    assert.equal(model.querySelector(".modelWindow").value, "");
    assert.match(model.querySelector(".modelWindowHint").textContent, /按对话窗口规划/u);
    assert.equal(model.querySelector(".modelStructuredOutput").checked, false);
    await h.click("saveRoleChannel");
    assert.match(h.byId("roleChannelState").textContent, /已保存、热重载并回读确认/,
      h.byId("roleChannelActionState").textContent);
    assert.equal(h.byId("roleChannelModels").querySelector(".modelCaps").value, "tool_calling");
    assert.equal(h.byId("apiKey").value, "");
    assert.deepEqual(h.guardKinds(), []);
    assert.deepEqual(h.calls.map(([path, body]) => [path, Boolean(body)]),
      [["/api/llm/channels", false], ["/api/llm/channels", true], ["/api/llm/channels", false]]);
    assert.equal(h.calls[1][1].original_channel_id, null);
    assert.equal(h.calls[1][1].enabled, true);
    assert.deepEqual(h.calls[1][1].models[0].capabilities, []);
    assert.equal(h.calls[1][1].options.model_context_window_tokens, undefined);
  } finally { h.close(); }
});

test("editing chat capabilities preserves unavailable and explicitly disabled channels", async t => {
  for (const [name, activation_explicit, state] of [
    ["unavailable", false, "unavailable"],
    ["explicitly disabled", true, undefined],
    ["explicitly disabled with a retained marker", true, "missing_model"],
  ]) await t.test(name, async () => {
    const options = { api_variant: "openai_chat_completions", ...(state ? { configuration_state: state } : {}) };
    const h = modelHarness("model-chat", {
      channelOverrides: { provider_id: "volcengine", enabled: false, activation_explicit, options },
      saveChannel: channelSaveProjection,
    });
    try {
      await h.mount();
      h.byId("roleChannelModels").querySelector(".modelStructuredOutput").click();
      await h.click("saveRoleChannel");
      const writes = h.calls.filter(([, body]) => body);
      assert.equal(writes.length, 1);
      const payload = writes[0][1];
      assert.equal(payload.enabled, false);
      assert.deepEqual(plain(payload.options), options);
      assert.deepEqual(plain(payload.models[0].capabilities), ["structured_output"]);
      assert.match(h.byId("roleChannelState").textContent, /回读确认/u);
      assert.equal(h.byId("roleChannelModels").querySelector(".modelStructuredOutput").checked, true);
    } finally { h.close(); }
  });
});

test("adding the first model still activates a registered incomplete chat channel", async () => {
  const h = modelHarness("model-chat", {
    channelOverrides: { enabled: false, activation_explicit: false, models: [],
      options: { api_variant: "responses", configuration_state: "missing_model" } },
    saveChannel: channelSaveProjection,
  });
  try {
    await h.mount();
    await h.click("addRoleChannelModel");
    const row = h.byId("roleChannelModels").querySelector(".modelRow");
    row.querySelector(".modelId").value = "first-model";
    row.querySelector(".providerModel").value = "first-model";
    row.querySelector(".modelStructuredOutput").click();
    await h.click("saveRoleChannel");
    const payload = h.calls.find(([, body]) => body)[1];
    assert.equal(payload.enabled, true);
    assert.deepEqual(plain(payload.options), { api_variant: "responses" });
    assert.match(h.byId("roleChannelState").textContent, /回读确认/u);
  } finally { h.close(); }
});

test("Forge chat edits context and structured output across pages without mutating unseen settings", async () => {
  const model = (model_id, capabilities = ["tool_calling"]) => ({
    model_id, provider_model: "model-" + model_id, operations: ["chat"], capabilities, default_parameters: { temperature: 0.5 },
  });
  const options = { api_variant: "responses", context_window_tokens: 512_000, context_window: 384_000,
    model_context_window_tokens: { editable: 256_000, removed: 900_000, unseen: 400_000, "old-extension": { keep: true } },
    extra: { nested: [1, "preserve"] } };
  const h = modelHarness("model-chat", { channelOverrides: { options, models: [
    model("editable", ["tool_calling", "structured_output", "custom"]), model("manual"), model("removed"), model("unseen"),
  ] }, saveChannel: channelSaveProjection });
  const controls = selector => h.byId("roleChannelModels").querySelector(selector);
  const edit = (selector, text) => {
    const input = controls(selector);
    input.value = text;
    input.dispatchEvent(new h.win.Event("input", { bubbles: true }));
  };
  const page = page => h.pagers.get("roleModelPager").onChange({ page, pageSize: 1 });
  const writes = () => h.calls.filter(([, body]) => body).map(([, body]) => body);
  try {
    await h.mount();
    page(1);
    assert.equal(controls(".modelWindow").value, "256000");
    assert.match(controls(".modelWindowHint").textContent, /只限制此模型渠道，不更改对话窗口。留空继承 384,000 token/u);
    assert.equal(controls(".modelStructuredOutput").checked, true);
    assert.equal(controls(".modelCaps").value, "tool_calling;custom");
    edit(".modelWindow", "1e6");
    assert.throws(() => page(2), /上下文窗口.*整数/u);
    assert.equal(controls(".modelId").value, "editable");
    await h.click("saveRoleChannel");
    assert.equal(writes().length, 0);
    assert.equal(controls(".modelWindow").value, "1e6");

    edit(".modelWindow", "512000");
    edit(".modelId", "renamed");
    controls(".modelStructuredOutput").click();
    page(2);
    assert.equal(controls(".modelWindow").value, "");
    assert.match(controls(".modelWindowHint").textContent, /继承渠道配置：384,000 token/u);
    edit(".modelCaps", "tool_calling;structured_output");
    controls(".modelCaps").dispatchEvent(new h.win.Event("change", { bubbles: true }));
    assert.equal(controls(".modelStructuredOutput").checked, true);
    page(3);
    controls(".removeRoleChannelModel").click();
    page(1);
    assert.equal(controls(".modelWindow").value, "512000");
    assert.equal(controls(".modelStructuredOutput").checked, false);
    await h.click("saveRoleChannel");
    assert.match(h.byId("roleChannelState").textContent, /回读确认/u, h.byId("roleChannelActionState").textContent);
    const retained = { unseen: 400_000, "old-extension": { keep: true } };
    assert.deepEqual(writes()[0].options, { ...options, model_context_window_tokens: { ...retained, renamed: 512_000 } });
    assert.deepEqual(writes()[0].models, [model("renamed", ["tool_calling", "custom"]),
      model("manual", ["tool_calling", "structured_output"]), model("unseen")].map(item =>
        item.model_id === "renamed" ? { ...item, provider_model: "model-editable" } : item));
    assert.equal(writes()[0].api_key, "");
    assert.equal(controls(".modelWindow").value, "512000");

    edit(".modelWindow", "");
    await h.click("saveRoleChannel");
    assert.deepEqual(writes()[1].options, { ...options, model_context_window_tokens: retained });
    assert.match(controls(".modelWindowHint").textContent, /继承渠道配置：384,000 token/u);
  } finally { h.close(); }
});

test("Forge vision edit does not invent a chat model or drop operations of an existing mixed model", async () => {
  const model = (model_id, operations) => ({
    model_id, provider_model: "model-" + model_id, operations, capabilities: ["vision_input"], default_parameters: {},
  });
  const models = [model("plain", ["image_understanding"]), model("mixed", ["image_understanding", "chat"])];
  const h = modelHarness("model-vision", { channelOverrides: { channel_role: "vision", models }, saveChannel: channelSaveProjection });
  try {
    await h.mount();
    assert.equal(h.byId("roleChannelModels").querySelector(".modelWindow, .modelStructuredOutput"), null);
    await h.click("saveRoleChannel");
    const payload = h.calls.find(([, body]) => body)[1];
    assert.deepEqual(payload.models, models);
    assert.equal(payload.options.model_context_window_tokens, undefined);
    assert.match(h.byId("roleChannelState").textContent, /回读确认/u);
  } finally { h.close(); }
});

test("the generic save confirms every channel role without treating JSON keys or sets as ordered", async t => {
  const cases = [
    ["chat", "deepseek", "chat"],
    ["chat", "ollama", "chat"],
    ["vision", "volcengine", "image_understanding"],
    ["tts", "qwen", "text_to_speech"],
    ["stt", "volcengine", "speech_to_text"],
    ["embedding", "glm", "embedding"],
    ["rerank", "glm", "rerank"],
  ];
  for (const [role, adapter, operation] of cases) await t.test(role + " " + adapter, async () => {
    const h = modelHarness("model-" + role, {
      channelOverrides: {
        provider_id: adapter, adapter, channel_role: role, options: {},
        auth_kind: adapter === "ollama" ? "none" : "bearer", api_key_present: false,
        credential_ref_present: adapter !== "ollama",
        models: [{ model_id: "m1", provider_model: "model-one", operations: [operation],
          capabilities: ["z", "a"], default_parameters: { nested: { first: 1, second: [2, 3] } } }],
      },
      saveChannel: channelSaveProjection,
      readChannel: channel => ({ ...channel,
        options: { b: 2, a: 1, ...(role === "tts" ? { voice: "fixture-voice" } : {}) },
        models: channel.models.map(model => ({ ...model, capabilities: ["a", "z"],
          default_parameters: { nested: { second: [2, 3], first: 1 } } })),
      }),
    });
    try {
      await h.mount();
      h.input("optionsJson", '{"a":1,"b":2}');
      h.input("headersJson", '{"X-Fixture":"value"}');
      if (role === "tts") h.input("channelVoice", "fixture-voice");
      await h.click("saveRoleChannel");
      assert.match(h.byId("roleChannelState").textContent, /已保存、热重载并回读确认/,
        h.byId("roleChannelActionState").textContent);
      assert.equal(h.calls[1][1].original_channel_id, "saved-chat");
      assert.deepEqual(h.guardKinds(), []);
    } finally { h.close(); }
  });
});

test("save confirmation rejects an agreed-on stale write and mismatches after the reply", async t => {
  const cases = [
    { name: "both snapshots lose an option", saved: channel => ({ ...channel, options: { api_variant: "responses" } }) },
    { name: "both snapshots lose a header", saved: channel => ({ ...channel, headers: {} }) },
    { name: "readback loses a credential", confirmed: channel => ({ ...channel, api_key_present: false }) },
    { name: "readback changes an ordered parameter", confirmed: channel => ({ ...channel,
      models: channel.models.map(model => ({ ...model, default_parameters: { stop: ["b", "a"] } })) }) },
  ];
  for (const { name, saved, confirmed } of cases) await t.test(name, async () => {
    const h = modelHarness("model-chat", {
      channelOverrides: { models: [{ model_id: "m1", provider_model: "model-one",
        operations: ["chat"], capabilities: ["tool_calling"], default_parameters: { stop: ["a", "b"] } }] },
      saveChannel: (body, previous) => {
        const channel = channelSaveProjection(body, previous);
        return saved ? saved(channel) : channel;
      },
      readChannel: confirmed,
    });
    try {
      await h.mount();
      const options = '{"api_variant":"responses","provider_option":true}';
      h.input("optionsJson", options);
      h.input("headersJson", '{"X-Fixture":"value"}');
      const pending = h.click("saveRoleChannel");
      assert.equal(h.byId("saveRoleChannel").matches(":disabled"), true);
      assert.ok(h.guardKinds().includes("block"));
      await pending;
      assert.match(h.byId("roleChannelActionState").textContent, /已提交.*渠道未按提交内容回读/);
      assert.equal(h.byId("optionsJson").value, options);
      assert.equal(h.byId("saveRoleChannel").matches(":disabled"), false);
      assert.ok(h.guardKinds().includes("confirm"));
      assert.equal(h.calls.filter(([, body]) => body).length, 1);
    } finally { h.close(); }
  });
});

test("saving the primary model waits for completion and preserves the specialist draft", async () => {
  const h = modelHarness();
  try {
    await h.mount();
    await tick();
    const prompt = h.byId("roleVisionPromptHome");
    assert.equal(h.byId("beichenPrimarySearch").querySelector("select")?.value, "local_no_api");
    h.input("roleVisionPromptHome", "unsaved specialist draft");
    const pause = h.pauseWrite(), pending = h.click("savePrimaryModel");
    await tick();
    assert.ok(h.guardKinds().includes("block"));
    assert.equal(h.byId("saveSpecialistModels").disabled, true);
    assert.equal(prompt.value, "unsaved specialist draft");
    assert.equal(h.calls.filter(([path, body]) => path === "/api/module01/settings" && body).length, 1);
    pause.resolve();
    await pending;
    assert.equal(h.byId("roleVisionPromptHome"), prompt, "a group save must not recreate unrelated inputs");
    assert.equal(prompt.value, "unsaved specialist draft");
    assert.match(h.byId("primaryModelAction").textContent, /已保存并回读确认/);
    assert.ok(h.guardKinds().includes("confirm"), "the other group's draft must remain dirty");
    assert.equal(h.byId("saveSpecialistModels").disabled, false);
  } finally { h.close(); }
});

test("model row rerenders cannot reenable probes against a dirty connection", async () => {
  const h = modelHarness("model-chat");
  try {
    await h.mount();
    assert.equal(h.byId("roleChannelEditor").querySelector(".testModelConnection").disabled, false);
    h.input("baseUrl", "https://draft.invalid/v1");
    assert.equal(h.byId("roleChannelEditor").querySelector(".testModelConnection").disabled, true);
    await h.click("addRoleChannelModel");
    assert.ok([...h.byId("roleChannelEditor").querySelectorAll(".testModelConnection")].every(button => button.disabled));
    const parameters = h.byId("roleChannelModels").querySelector(".modelParams");
    parameters.value = "{ invalid draft";
    const count = h.byId("roleChannelModels").querySelectorAll(".modelRow").length;
    await h.click("addRoleChannelModel");
    assert.equal(h.byId("roleChannelModels").querySelectorAll(".modelRow").length, count);
    assert.equal(parameters.value, "{ invalid draft");
    assert.match(h.byId("roleChannelActionState").textContent, /格式不正确.*当前输入已保留/);
    assert.equal(h.calls.filter(([path]) => path.endsWith("/models/test")).length, 0);
    assert.doesNotMatch(h.byId("routeState").textContent, /模型可用/);
  } finally { h.close(); }
});

test("model pages start only their required reads concurrently and discard stale responses", async () => {
  const cases = [
    ["model-home", ["/api/llm/channels", "/api/settings", "/api/module01/settings"]],
    ["", ["/api/llm/channels", "/api/settings"]],
    ...["chat", "vision", "tts", "stt", "embedding", "rerank"].map(role => ["model-" + role, ["/api/llm/channels"]]),
  ];
  for (const [view, expected] of cases) {
    const pending = deferred();
    const calls = [];
    const h = harness(view, ["model-connection.js", "model-local-speech.js", "model.js"], path => { calls.push(path); return pending.promise; });
    try {
      const load = h.win.loadForgeChannels();
      assert.deepEqual(calls, expected, view);
      h.leave();
      h.win.app.innerHTML = "<h2>new page</h2>";
      pending.resolve({ channels: [] });
      await load;
      assert.equal(h.win.app.textContent, "new page");
    } finally { h.close(); }
  }
});

test("a saved channel must read back its edited URL and models before the draft is cleared", async () => {
  const h = modelHarness("model-chat");
  try {
    await h.mount();
    h.input("baseUrl", "https://draft.invalid/v1");
    await h.click("saveRoleChannel");
    assert.match(h.byId("roleChannelActionState").textContent, /已提交.*未能确认最新状态/);
    assert.equal(h.byId("baseUrl").value, "https://draft.invalid/v1");
    assert.ok(h.guardKinds().includes("confirm"));
    assert.equal(h.calls.filter(([path, body]) => path === "/api/llm/channels" && body).length, 1);
    assert.equal(h.byId("roleChannelEditor").querySelector(".testModelConnection").disabled, true);
  } finally { h.close(); }
});

test("automation validates the post-save snapshot before replacing an editable draft", async () => {
  const item = { task_id: "test-task", display_name: "Test task", editable_settings: { timezone_name: "Asia/Hong_Kong" } };
  let updated = false;
  const calls = [];
  const h = harness("automation-system", ["automation.js"], async (path, body) => {
    calls.push([path, body]);
    if (body) { updated = true; return { ok: true }; }
    return { items: [plain(item)], total: 1, page: 1, page_size: 20, module_health: {} };
  });
  try {
    await h.win.loadAutomation();
    h.win.app.querySelector("[data-automation-detail]").onclick();
    const input = h.byId("automationDetail").querySelector("input");
    input.value = "UTC"; input.dispatchEvent(new h.win.Event("input", { bubbles: true }));
    await h.click("saveAutomationSettings");
    assert.equal(updated, true);
    assert.equal(h.byId("automationDetail").querySelector("input"), input);
    assert.equal(input.value, "UTC");
    assert.match(h.byId("automationState").textContent, /已提交.*未能确认最新状态/);
    assert.ok(h.guardKinds().includes("confirm"));
    assert.equal(calls.filter(([, body]) => body).length, 1);
  } finally { h.close(); }
});

test("closing a terminal view retires only its display polling", async () => {
  const h = harness("basic-errors", ["diagnostics.js"], async () => ({ trace_records: [], terminal_lines: [{ line: "first" }, { line: "second" }] }));
  const timers = new Map();
  h.win.setInterval = callback => { const id = timers.size + 1; timers.set(id, callback); return id; };
  h.win.clearInterval = id => timers.delete(id);
  try {
    await h.win.loadTerminal();
    assert.equal(h.byId("terminalBox").textContent, "first\nsecond");
    h.click("auto");
    await tick();
    assert.equal(timers.size, 1);
    h.leave();
    assert.equal(timers.size, 0);
  } finally { h.close(); }
});
