import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const root = resolve(import.meta.dirname, "../..");

test("production SoVITS editor preserves selection and reports bounded reference and upload failures", { timeout: 90000 }, async () => {
  const output = process.env.YICHEN_SOVITS_UI_OUTPUT || join(root, ".validation/voice-accept/ui");
  await mkdir(output, { recursive: true });
  const modulePath = process.env.PLAYWRIGHT_MODULE || join(process.env.USERPROFILE,
    ".cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright/index.mjs");
  const { chromium } = await import(pathToFileURL(modulePath).href);
  const browser = await chromium.launch({ headless: true,
    executablePath: process.env.YICHEN_TEST_BROWSER_EXECUTABLE || "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe" });
  const receipt = { kind: "production_renderer_synthetic_api_contract", status: "started", scenarios: [],
    actual_app_started: false, private_weight_bytes_read: 0, model_calls: 0, historical_b07_screenshot: false };
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.setContent('<main id="editor"></main>');
    for (const file of ["shell.css", "components.css", "settings-content.css", "responsive.css"])
      await page.addStyleTag({ content: await readFile(join(root, "core/beichen_hub/native_ui", file), "utf8") });
    await page.addScriptTag({ content: await readFile(join(root, "core/beichen_hub/native_ui/model-local-speech.js"), "utf8") });
    await page.evaluate(() => {
      window.byId = id => document.getElementById(id);
      window.escapeHtml = value => String(value ?? "").replace(/[&<>"']/g,
        c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
      window.jsonBody = value => value;
      window.modelConnectionTestHtml = () => "";
      window.bindModelConnectionTests = () => {};
      const embedded = voice_id => ({ voice_id, label: voice_id, status: "not_verified", modes: ["cpu_fp32", "gpu_fp32", "gpu_fp16"],
        weights: { gpt: "GPT.ckpt", sovits: "SoVITS.pth" }, reference: { audio: "reference.wav", text: "Synthetic reference", language: "en" },
        reference_status: "embedded" });
      window.fixture = {
        calls: [], task: null, unknownUpload: false,
        saved: { channel_id: "gpt_sovits_minimal", provider_id: "gpt_sovits_minimal", adapter: "gpt_sovits_minimal", channel_role: "tts",
          enabled: false, auth_kind: "none", models: [{ model_id: "gpt_sovits_minimal_v2proplus", operations: ["text_to_speech"] }],
          options: { voice: "personal-a", mode: "cpu_fp32", references: {} }, local_runtime_binary_modes: ["cpu_fp32"],
          local_voice_catalog: [embedded("personal-a"), embedded("personal-b"), { ...embedded("official-base"), reference: {}, reference_status: "required" }] },
      };
      window.snapshot = () => ({ channels: [structuredClone(fixture.saved)], runtime: { channels: { gpt_sovits_minimal: { status: "not_verified" } } } });
      window.api = async (url, body) => {
        fixture.calls.push({ url, write: body !== undefined });
        if (url === "/api/llm/channels") {
          if (body) fixture.saved = structuredClone(body);
          return snapshot();
        }
        if (url === "/api/llm/sovits/imports" && body === undefined) return {
          capabilities: { native_pair: { available: true }, chunk_bytes: 1048576, max_weight_bytes: 1073741824, max_reference_bytes: 8388608 },
          tasks: fixture.task ? [structuredClone(fixture.task)] : [], recovery_required: false,
        };
        if (url === "/api/llm/sovits/imports" && body) {
          fixture.task = { task_id: "import-" + "b".repeat(32), state: "uploading", phase: "upload", selected: false,
            files: body.files.map(row => ({ ...row, received_bytes: 0 })) };
          return structuredClone(fixture.task);
        }
        if (url === "/api/llm/sovits/imports/chunk" && fixture.unknownUpload) throw new TypeError("Synthetic transport failure");
        if (url === "/api/llm/sovits/imports/cancel") { fixture.task.state = "cancelled"; return structuredClone(fixture.task); }
        throw new Error("Unexpected synthetic API request");
      };
      window.render = () => createLocalSpeechEditors({ channels: snapshot(), isCurrent: () => true }, () => {})
        .renderSovitsEditor(byId("editor"), structuredClone(fixture.saved));
      render();
    });
    const run = id => page.evaluate(async id => { await byId(id).onclick(); }, id);
    const writes = () => page.evaluate(() => fixture.calls.filter(row => row.write).length);
    await page.locator("#sovitsVoice").selectOption("personal-b");
    await run("sovitsRefresh");
    assert.equal(await page.locator("#sovitsVoice").inputValue(), "personal-b");
    assert.match(await page.locator("#sovitsSavedVoice").textContent(), /personal-a/);
    assert.equal(await writes(), 0);
    receipt.scenarios.push({ name: "unsaved_selection_survives_refresh", status: "passed" });

    for (const [id, name] of [["sovitsGptFile", "synthetic.ckpt"], ["sovitsWeightFile", "synthetic.pth"]])
      await page.locator(`#${id}`).setInputFiles({ name, mimeType: "application/octet-stream", buffer: Buffer.from("synthetic") });
    await page.evaluate(() => { window.inputsBeforeSave = [byId("sovitsGptFile"), byId("sovitsWeightFile")]; });
    await run("sovitsSave");
    assert.match(await page.locator("#sovitsState").textContent(), /参数已保存并回读确认/);
    assert.equal(await page.evaluate(() => inputsBeforeSave.every(input => byId(input.id) === input)), true);
    assert.equal(await writes(), 1);
    await page.evaluate(() => render());
    assert.equal(await page.locator("#sovitsVoice").inputValue(), "personal-b");
    receipt.scenarios.push({ name: "confirmed_save_and_renderer_reopen_keep_selected_voice", status: "passed",
      actual_backend_persistence: false, file_inputs_preserved_during_save: true });

    await page.locator("#sovitsVoice").selectOption("official-base");
    assert.match(await page.locator("#sovitsReferenceState").textContent(), /音频未选择.*文本未填写/);
    const beforeMissing = await writes();
    await run("sovitsSave");
    assert.equal(await writes(), beforeMissing);
    assert.match(await page.locator("#sovitsState").textContent(), /必须同时选择音频并填写其对应文本/);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({ path: join(output, "current-missing-reference-synthetic.png"), fullPage: true });
    receipt.scenarios.push({ name: "missing_reference_has_actionable_ui_and_blocks_save", status: "passed" });

    await page.locator("#sovitsVoice").selectOption("personal-b");
    assert.match(await page.locator("#sovitsReferenceState").textContent(), /使用声库自带参考/);
    assert.equal(await page.locator("#sovitsUseCustomReference").isChecked(), false);
    await page.evaluate(() => { byId("sovitsMode").value = "gpu_fp16"; });
    const beforeMode = await writes();
    await run("sovitsSave");
    assert.equal(await writes(), beforeMode);
    assert.match(await page.locator("#sovitsState").textContent(), /当前独立环境中不可用/);
    await page.evaluate(() => { byId("sovitsMode").value = "cpu_fp32"; });
    receipt.scenarios.push({ name: "embedded_reference_and_unavailable_mode_remain_explicit", status: "passed" });

    await page.evaluate(() => { fixture.saved.local_voice_catalog = fixture.saved.local_voice_catalog.filter(row => row.voice_id !== "personal-b"); });
    await run("sovitsRefresh");
    assert.equal(await page.locator("#sovitsVoice").inputValue(), "personal-b");
    assert.match(await page.locator("#sovitsVoice option:checked").textContent(), /未安装/);
    assert.match(await page.locator("#sovitsSavedVoice").textContent(), /personal-b/);
    receipt.scenarios.push({ name: "missing_saved_voice_does_not_silently_fall_back", status: "passed" });

    await page.evaluate(() => {
      fixture.saved.local_voice_catalog.push({ voice_id: "personal-b", label: "personal-b", status: "not_verified", modes: ["cpu_fp32"],
        weights: { gpt: "GPT.ckpt", sovits: "SoVITS.pth" }, reference: { audio: "reference.wav", text: "Synthetic", language: "en" } });
      fixture.task = null; fixture.unknownUpload = true; render();
    });
    await page.locator("#sovitsPreparePanel > summary").click();
    await page.waitForFunction(() => !byId("sovitsPrepareAvailability").textContent.includes("尚未检查"));
    for (const [id, name] of [["sovitsGptFile", "synthetic.ckpt"], ["sovitsWeightFile", "synthetic.pth"]])
      await page.locator(`#${id}`).setInputFiles({ name, mimeType: "application/octet-stream", buffer: Buffer.from("synthetic") });
    const beforeUpload = await page.evaluate(() => fixture.calls.length);
    await run("sovitsPrepareStart");
    const upload = await page.evaluate(start => ({ calls: fixture.calls.slice(start), text: byId("sovitsPrepareState").textContent,
      voice: byId("sovitsVoice").value, saved: fixture.saved.options.voice,
      files: [byId("sovitsGptFile").files[0].name, byId("sovitsWeightFile").files[0].name] }), beforeUpload);
    assert.match(upload.text, /导入未确认.*Synthetic transport failure/);
    assert.equal(upload.voice, "personal-b"); assert.equal(upload.saved, "personal-b");
    assert.deepEqual(upload.files, ["synthetic.ckpt", "synthetic.pth"]);
    assert.deepEqual(upload.calls.filter(row => row.write).map(row => row.url), ["/api/llm/sovits/imports",
      "/api/llm/sovits/imports/chunk", "/api/llm/sovits/imports/cancel"]);
    await page.setViewportSize({ width: 1440, height: 1000 });
    await page.screenshot({ path: join(output, "current-upload-unknown-synthetic.png"), fullPage: true });
    receipt.scenarios.push({ name: "synthetic_unknown_upload_reports_failure_keeps_files_and_does_not_retry_chunk", status: "passed",
      synthetic_checkpoint_bytes: 18, explicit_known_task_cancel_calls: 1, complete_calls: 0 });

    await page.evaluate(() => { fixture.task = { ...fixture.task, state: "failed", phase: "checking_weights", error: "model.native_weights_rejected" }; });
    await run("sovitsPrepareRefresh");
    assert.equal(await page.locator("#sovitsPrepareState").getAttribute("role"), "alert");
    assert.match(await page.locator("#sovitsPrepareState").textContent(), /最近导入失败/);
    assert.match(await page.locator("#sovitsPrepareDiagnosticText").textContent(), /model.native_weights_rejected/);
    assert.equal(await page.locator("#sovitsVoice").inputValue(), "personal-b");
    assert.deepEqual(errors, []);
    receipt.scenarios.push({ name: "known_terminal_import_failure_is_visible_without_selection_change", status: "passed" });
    receipt.page_errors = errors;
    receipt.status = "passed";
  } catch (error) {
    receipt.status = "failed";
    receipt.failure = { name: error.name, code: error.code || null };
    throw error;
  } finally {
    await browser.close();
    await writeFile(join(output, "receipt.json"), JSON.stringify(receipt, null, 2) + "\n");
  }
});
