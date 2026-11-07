import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const source = await readFile(resolve(root, "core/beichen_hub/native_ui/persona.js"), "utf8");
const styles = await Promise.all(["shell.css", "components.css", "v3.css", "responsive.css"].map((name) =>
  readFile(resolve(root, "core/beichen_hub/native_ui", name), "utf8")));
const browser = await chromium.launch({ headless: true,
  ...(process.env.YICHEN_CHROMIUM_PATH ? { executablePath: process.env.YICHEN_CHROMIUM_PATH } : {}),
});
try {
  const page = await browser.newPage({ viewport: { width: 1000, height: 750 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.setContent('<main><div id="app"></div></main>');
  await page.addStyleTag({ content: styles.join("\n") });
  await page.addScriptTag({ content: `
    const app = document.getElementById("app"), v3View = "persona-runtime";
    const byId = (id) => document.getElementById(id);
    const escapeHtml = (value) => String(value).replace(/[&<>"]/g, (character) =>
      ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"})[character]);
    const routeValue = (route) => route.channel_id + "/" + route.model_id;
    const jsonBody = (payload) => ({method:"POST", body:JSON.stringify(payload)});
    window.debugSettingsTest = {calls:[], conflict:false, settings:{
      revision:4, personality_model:{revision:0, routes:[]},
      conversation_debug:{cot_enabled:false}, context_limits:{max_context_tokens:16000},
      soft_budget:{initial:{},renewal:{}}, emergency_boundaries:{} }};
    const api = async (path, options) => {
      if (path !== "/api/module01/settings") throw new Error("Unexpected endpoint");
      const test = window.debugSettingsTest;
      if (!options) return structuredClone(test.settings);
      const payload = JSON.parse(options.body);
      test.calls.push(payload);
      if (test.conflict) throw new Error("module01 runtime settings revision conflict");
      if (payload.expected_revision !== test.settings.revision) throw new Error("Stale revision");
      test.settings.revision++;
      test.settings.conversation_debug = payload.conversation_debug;
      return {settings:structuredClone(test.settings),receipt:{receipt_id:"isolated-receipt"}};
    };
    ${source}
    loadPersonaV3().then(() => {window.debugSettingsReady = true;});
  ` });
  await page.waitForFunction(() => window.debugSettingsReady === true);
  assert.equal(await page.locator("#runtimeCotEnabled").isChecked(), false);
  assert.equal(await page.locator(".settingsPageHeader h2").textContent(), "运行参数");
  await page.locator("#runtimeCotEnabled").check();
  await page.locator("#saveConversationDebug").click();
  await page.waitForFunction(() => window.debugSettingsTest.settings.revision === 5);
  assert.equal(await page.locator("#runtimeCotEnabled").isChecked(), true);
  assert.equal(await page.locator("#saveModule01Model").count(), 0);
  assert.equal(await page.locator(".settingsPageHeader h2").textContent(), "运行参数");
  await page.locator("#runtimeCotEnabled").uncheck();
  await page.locator("#saveConversationDebug").click();
  await page.waitForFunction(() => window.debugSettingsTest.settings.revision === 6);
  const calls = await page.evaluate(() => window.debugSettingsTest.calls);
  assert.deepEqual(calls, [
    {action:"update_runtime_policy", expected_revision:4, conversation_debug:{cot_enabled:true}},
    {action:"update_runtime_policy", expected_revision:5, conversation_debug:{cot_enabled:false}},
  ], "the debug checkbox must not save model, context, budget or output-mode changes");
  await page.evaluate(() => {window.debugSettingsTest.conflict = true;});
  await page.locator("#runtimeCotEnabled").check();
  await page.locator("#saveConversationDebug").click();
  await page.waitForFunction(() => document.getElementById("conversationDebugState")?.textContent.includes("revision conflict"));
  assert.equal(await page.locator("#runtimeCotEnabled").isChecked(), false);
  assert.equal(await page.locator("#saveConversationDebug").isEnabled(), true);
  assert.equal(await page.locator("#saveModule01Model").count(), 0);
  assert.deepEqual(errors, []);
  await mkdir(resolve(root, ".tmp"), {recursive:true});
  await page.screenshot({path:resolve(root, ".tmp/conversation-debug-settings.png")});
  console.log("PASS: runtime-page CoT debug default, isolated save, readback and revision-conflict behavior in a real browser.");
} finally {
  await browser.close();
}
