import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const root = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const load = name => readFileSync(new URL(name, root), "utf8");
const snapshot = {
  revision: 0,
  agents: [
    { id: "codex", label: "Codex", installed: true, efforts: ["medium", "high"] },
    { id: "antigravity", label: "Antigravity", installed: false, efforts: ["low", "max"] },
    { id: "claude_code", label: "Claude Code", installed: true, efforts: ["low", "high"] },
  ].map(row => ({ ...row, enabled: false, model: "", effort: "" })),
};
const tick = () => new Promise(resolve => setTimeout(resolve, 0));

test("external CLI Settings detects, stores model and effort with consent, and only opens official login", async () => {
  const dom = new JSDOM("<!doctype html><div id='app'></div>", {
    runScripts: "outside-only", url: "http://127.0.0.1:8765/channels?v3=model-external-cli#access_token=fixture-token",
  });
  try {
    const { window } = dom;
    const seen = [];
    let allowed = false, state = structuredClone(snapshot), loseSave = false, invalidScope = false;
    window.confirm = () => allowed;
    window.fetch = async (url, options) => {
      assert.equal(options.headers["X-Yichen-Embed-Token"], "fixture-token");
      const payload = options.body ? JSON.parse(options.body) : null;
      seen.push({ url, payload });
      if (payload && invalidScope)
        return { ok: false, status: 400, json: async () => ({ error: "external_cli_isolation_unavailable" }) };
      let value = state;
      if (url.endsWith("/login")) value = { login_window_started: true };
      else if (payload) {
        assert.equal(payload.expected_revision, state.revision);
        assert.deepEqual(Object.keys(payload).sort(), ["cli_id", "expected_revision", "settings"]);
        state = { revision: state.revision + 1, agents: state.agents.map(row => row.id === payload.cli_id
          ? { ...row, ...payload.settings } : row) };
        if (loseSave) throw new Error("fixture lost response");
        value = state;
      }
      return { ok: true, json: async () => structuredClone(value) };
    };
    let shared = load("shared.js");
    for (const [needle, replacement] of Object.entries({ PATH: "/channels", EMBEDDED: "true", ASSISTANT_NAME_JSON: '"Fixture"', ASSISTANT_AVATAR_ATTR_JSON: '""' }))
      shared = shared.replaceAll(`{{${needle}}}`, replacement);
    await window.eval(`${shared}\nfunction memeIcon() { return ''; }\n${load("external-cli.js")}\nloadExternalCliSettings()`);
    const doc = window.document;
    const form = id => doc.querySelector(`[data-external-cli-agent="${id}"]`);
    const set = (control, value) => {
      control[control.type === "checkbox" ? "checked" : "value"] = value;
      control.dispatchEvent(new window.Event("input", { bubbles: true }));
    };
    assert.equal(seen.length, 1);
    assert.equal(doc.querySelector('input[type="password"]'), null);
    assert.match(form("antigravity").parentElement.textContent, /未安装，请先安装官方 CLI/u);
    assert.ok(form("antigravity").elements.login.disabled);
    set(form("codex").elements.enabled, true);
    set(form("codex").elements.model, "known.model");
    set(form("codex").elements.effort, "high");
    form("codex").elements.save.click();
    assert.equal(seen.length, 1, "not enabled without owner confirmation");
    allowed = true;
    form("codex").elements.save.click();
    await tick();
    assert.deepEqual(seen[1].payload.settings, { enabled: true, model: "known.model", effort: "high" });
    form("codex").elements.login.click();
    await tick();
    assert.deepEqual(seen[2], { url: "/api/llm/external-cli/login", payload: { cli_id: "codex" } });
    assert.match(doc.getElementById("externalCliNotice").textContent, /登录状态未验证/u);
    set(form("codex").elements.effort, "medium");
    loseSave = true;
    form("codex").elements.save.click();
    await tick();
    assert.ok(form("codex").elements.save.disabled);
    assert.match(doc.getElementById("externalCliNotice").textContent, /不会自动重提/u);
    doc.getElementById("externalCliRefresh").click();
    await tick();
    assert.equal(form("codex").elements.effort.value, "medium");
    assert.equal(seen.filter(row => row.url === "/api/llm/external-cli" && row.payload).length, 2);
    invalidScope = true;
    set(form("codex").elements.effort, "high");
    form("codex").elements.save.click();
    await tick();
    assert.match(doc.getElementById("externalCliNotice").textContent, /无法安全隔离，未保存/u);
    assert.equal(form("codex").elements.effort.value, "high");
    form("codex").elements.login.click();
    await tick();
    assert.match(doc.getElementById("externalCliNotice").textContent, /未打开原厂授权窗口/u);
  } finally {
    dom.window.close();
  }
});
