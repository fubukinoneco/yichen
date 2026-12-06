import assert from "node:assert/strict";
import test from "node:test";
import { mkdir } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));
const ui = resolve(root, "core/beichen_hub/native_ui");
const output = resolve(root, process.env.YICHEN_SOVITS_DEPS_EVIDENCE_ROOT || ".validation/rel16/sovits-gate-browser");

test("SoVITS checks explicitly, restores cached unlock, and keeps in-flight import cancellation", { timeout: 90_000 }, async () => {
  await mkdir(output, { recursive: true });
  const { chromium } = await import(pathToFileURL(resolve(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT, "index.mjs")).href);
  const browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH });
  let page;
  try {
    page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
    const errors = [], requests = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.route("**/*", route => { requests.push(route.request().url()); return route.abort(); });
    await page.setContent('<meta charset="utf-8"><meta name="viewport" content="width=device-width"><body class="v3-shell settings-standard"><main class="v3PageContent settings-page"><div id="roleChannelEditor" class="detailPane"></div></main></body>');
    for (const name of ["shell.css", "canvas.css", "components.css", "responsive.css", "v3.css", "settings-foundation.css", "settings-content.css"])
      await page.addStyleTag({ path: resolve(ui, name) });
    for (const name of ["model-connection.js", "model-local-speech.js"])
      await page.addScriptTag({ path: resolve(ui, name) });
    await page.evaluate(() => {
      const calls = [], box = document.getElementById("roleChannelEditor");
      const ready = { schema_version: 1, available: true, modes: ["cpu_fp32", "gpu_fp32", "gpu_fp16"], missing: [], code: null };
      const missing = { schema_version: 1, available: false, modes: [], missing: ["torch", "torchaudio"], code: "runtime_dependency_missing" };
      const channel = { channel_id: "sovits", adapter: "gpt_sovits_minimal", models: [{ model_id: "sovits" }],
        options: { voice: "own", mode: "cpu_fp32" }, local_voice_catalog: [{ voice_id: "own", label: "Test voice", status: "not_verified", modes: ready.modes,
          weights: { gpt: "synthetic.ckpt", sovits: "synthetic.pth" }, reference: { audio: "reference.wav", text: "Fixture reference", language: "zh" } }] };
      let saved = null, settleCheck = null, settleRead = null, holdCatalog = false, task = null;
      const snapshot = () => ({ channels: [channel], sovits_dependencies: saved, runtime: { channels: {} } });
      Object.assign(window, {
        byId: id => document.getElementById(id), escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`),
        jsonBody: value => ({ method: "POST", body: JSON.stringify(value) }),
        beichenSettingsLocalPickerAvailable: () => true,
        beichenSettingsHostRequest: async (action, body) => {
          if (action !== "sovits_import" || body.action !== "pick") throw new Error("unexpected settings command");
          return { slot: body.slot, size_bytes: 7, file_name: body.slot === "gpt" ? "pending.ckpt" : "pending.pth",
            selection_ref: (body.slot === "gpt" ? "1" : "2").repeat(32) };
        },
        api: async (path, options) => {
          calls.push([path, options?.method || "GET"]);
          if (path.endsWith("/dependencies/check")) {
            if (options?.method !== "POST" || options.body !== "{}" || settleCheck) throw new Error("unexpected check request");
            return new Promise((done, reject) => { settleCheck = kind => {
              settleCheck = null;
              if (kind === "timeout") return reject(new Error("model.dependency_check_timeout: fixture"));
              saved = kind === "ready" ? ready : missing;
              done(saved);
            }; });
          }
          if (path === "/api/llm/channels" && !options) {
            const result = structuredClone(snapshot());
            return holdCatalog ? new Promise(done => { settleRead = () => { settleRead = null; holdCatalog = false; done(result); }; }) : result;
          }
          if (path === "/api/llm/sovits/imports" && !options) return { tasks: task ? [task] : [], recovery_required: false,
            capabilities: { native_pair: { available: saved?.available === true, code: "model.dependency_check_required" } } };
          if (path.endsWith("/imports/cancel")) {
            task = { ...task, state: "cancelled" };
            return task;
          }
          throw new Error("unexpected request: " + path);
        },
        sovitsFixture: {
          calls, resolveCheck: kind => settleCheck(kind), holdCatalog: () => { holdCatalog = true; }, releaseCatalog: () => settleRead(),
          activateImport: () => { task = { task_id: "import-synthetic", state: "preparing", phase: "checking_weights", files: [] }; },
          remount: () => createLocalSpeechEditors({ channels: snapshot(), isCurrent: () => true }, () => {}).renderSovitsEditor(box, channel),
        },
      });
      window.sovitsFixture.remount();
    });
    const checks = () => page.evaluate(() => window.sovitsFixture.calls.filter(([path]) => path.endsWith("/dependencies/check")).length);
    const check = page.locator("#sovitsDependencyCheck"), save = page.locator("#sovitsSave");
    const connection = page.getByRole("button", { name: "测试模型连接" });
    const issue = page.locator("#sovitsDependencyIssue"), importButton = page.locator("#sovitsPrepareStart");
    const waitText = (id, value) => page.waitForFunction(([id, value]) => document.getElementById(id).textContent.includes(value), [id, value]);
    await waitText("sovitsRuntimeState", "请检查依赖");
    assert.equal(await save.isDisabled(), true);
    assert.equal(await connection.isDisabled(), true);
    assert.equal(await page.locator("#sovitsChooseReference").isDisabled(), true);
    assert.equal(await checks(), 0);
    await page.screenshot({ path: resolve(output, "locked.png"), fullPage: true });

    await page.locator("#sovitsPreparePanel > summary").click();
    await page.locator("#sovitsGptFile").click();
    await page.locator("#sovitsWeightFile").click();
    assert.equal(await importButton.isDisabled(), true);
    await page.evaluate(() => window.sovitsFixture.holdCatalog());
    await page.locator("#sovitsRefresh").click();
    await check.click();
    await waitText("sovitsRuntimeState", "正在检查");
    await check.evaluate(button => button.click());
    assert.equal(await checks(), 1);
    await page.evaluate(() => window.sovitsFixture.resolveCheck("ready"));
    await waitText("sovitsRuntimeState", "依赖检查通过");
    await page.evaluate(() => window.sovitsFixture.releaseCatalog());
    await waitText("sovitsState", "音色状态已刷新");
    assert.equal(await save.isEnabled(), true);
    assert.equal(await connection.isEnabled(), true);
    assert.equal(await importButton.isEnabled(), true);
    assert.equal(await page.locator("#sovitsGptFileName").textContent(), "pending.ckpt");
    assert.match(await page.locator("#sovitsModeNote").textContent(), /CUDA 设备与实际合成尚未验证/);

    await page.evaluate(() => window.sovitsFixture.remount());
    assert.equal(await check.textContent(), "依赖复查");
    assert.equal(await save.isEnabled(), true);
    assert.equal(await checks(), 1);
    await check.click();
    await page.evaluate(() => window.sovitsFixture.resolveCheck("timeout"));
    await waitText("sovitsDependencyIssue", "检查超时");
    assert.equal(await save.isEnabled(), true);
    await page.screenshot({ path: resolve(output, "checked.png"), fullPage: true });

    await page.evaluate(() => window.sovitsFixture.activateImport());
    await page.locator("#sovitsPreparePanel > summary").click();
    await waitText("sovitsPrepareState", "检查两权重");
    const cancel = page.locator("#sovitsPrepareCancel");
    await check.click();
    await page.evaluate(() => window.sovitsFixture.resolveCheck("missing"));
    await waitText("sovitsDependencyIssue", "易辰设置的“依赖”页补全");
    assert.match(await issue.textContent(), /torch、torchaudio/);
    assert.equal(await issue.isVisible(), true);
    assert.equal(await save.isDisabled(), true);
    assert.equal(await connection.isDisabled(), true);
    assert.equal(await cancel.isEnabled(), true);
    assert.equal(await page.evaluate(() => window.sovitsFixture.calls.filter(([path]) => path.endsWith("/imports/cancel")).length), 0);
    await cancel.click();
    await waitText("sovitsPrepareState", "已取消导入");
    assert.equal(await checks(), 3);
    await page.setViewportSize({ width: 390, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await page.screenshot({ path: resolve(output, "missing-mobile.png"), fullPage: true });
    assert.deepEqual(errors, []);
    assert.deepEqual(requests, []);
  } catch (error) {
    await page?.screenshot({ path: resolve(output, "failure.png"), fullPage: true }).catch(() => {});
    throw error;
  } finally {
    await browser.close();
  }
});
