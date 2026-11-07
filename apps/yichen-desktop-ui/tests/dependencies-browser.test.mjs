import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_DEPS_EVIDENCE_ROOT || ".validation/deps-ui");
test("dependency settings read cached state, check explicitly and launch without polling", { timeout: 90_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ entryPoints: [resolve(root, "apps/yichen-desktop-ui/tests/fixtures/dependencies-ui.tsx")],
    bundle: true, format: "esm", platform: "browser", jsx: "automatic", outfile: resolve(output, "fixture.js"),
    loader: { ".woff2": "dataurl" }, define: { "process.env.NODE_ENV": '"production"' } });
  const { chromium } = await import(pathToFileURL(resolve(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT, "index.mjs")).href);
  const server = createServer(async (request, response) => {
    if (request.url === "/") return response.end('<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><style>:root{--color-text-muted:#59666d;--color-border-control:#ccd4d8;--color-surface-control:#f4f7f8;--color-text-primary:#192d39;--color-danger-text:#a23e35}body{font:14px system-ui;margin:0;padding:24px;box-sizing:border-box}h2{font-size:20px;margin:0}h3{font-size:15px}button,select{font:inherit}*{box-sizing:border-box}</style><div id="root"></div><script type="module" src="/fixture.js"></script>');
    if (!["/fixture.js", "/fixture.css"].includes(request.url)) return response.writeHead(404).end();
    response.setHeader("content-type", request.url.endsWith("css") ? "text/css" : "text/javascript");
    response.end(await readFile(resolve(output, request.url.slice(1))));
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  let browser, page;
  const report = { status: "running", errors: [], requests: [], cases: [], cleanup: {} };
  const snapshot = { schema_version: 1, current_build_id: "test-build", current_catalog_sha256: "a".repeat(64), stale: false,
    last_success: { checked_at_ms: 1793872800000, build_id: "test-build", catalog_sha256: "a".repeat(64), scope: "all",
      report: { core_ready: false, artifacts: [
        { id: "ocr-runtime", kind: "optional_runtime", required_for_core: false, state: "missing", reason_code: "maintenance.dependencies.files_missing", declared_version: "3.0.3", observed_version: null, packaging_preference: "must_bundle" },
        { id: "speech-stt", kind: "model_weights", required_for_core: false, startup_required: false, state: "satisfied", reason_code: "maintenance.dependencies.files_or_registration_only", declared_version: "1.0", observed_version: null, packaging_preference: "must_bundle" },
        { id: "sovits-runtime-gpu", kind: "optional_runtime", required_for_core: false, startup_required: false, state: "unknown", reason_code: "maintenance.dependencies.gpu_profile_not_validated", declared_version: null, observed_version: null, packaging_preference: "optional_external" },
      ] }, managed: [
        { family: "shared-gpu", state: "restart_required", active_env_id: null, pending_env_id: "test", blockers: ["gpu_synthesis_acceptance_required"] },
        { family: "cpu", state: "prepared_not_inference_verified", active_env_id: "old-cpu", pending_env_id: null, blockers: [] },
      ] }, last_error: null };
  try {
    browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH });
    page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
    page.on("pageerror", error => report.errors.push(error.message));
    await page.route("**/*", route => {
      const url = new URL(route.request().url());
      if (url.hostname === "127.0.0.1") return route.continue();
      report.requests.push(url.hostname); return route.abort();
    });
    await page.goto(`http://127.0.0.1:${server.address().port}`);
    await page.getByRole("button", { name: "检查依赖", exact: true }).waitFor();
    await page.waitForFunction(() => !document.querySelector('[aria-busy="true"]'));
    assert.deepEqual(await page.evaluate(() => window.dependencyFixture.calls), ["cache"]);
    await page.evaluate(() => window.dependencyFixture.mount());
    await page.waitForFunction(() => window.dependencyFixture.calls.length === 2 && !document.querySelector('[aria-busy="true"]'));
    assert.deepEqual(await page.evaluate(() => window.dependencyFixture.calls), ["cache", "cache"]);
    report.cases.push("empty cache never triggers an implicit scan, including remount");

    await page.evaluate(value => window.dependencyFixture.hold(value), snapshot);
    await page.getByRole("button", { name: "检查依赖", exact: true }).click();
    await page.waitForFunction(() => window.dependencyFixture.calls.includes("check"));
    assert.equal(await page.getByRole("button", { name: "检查依赖", exact: true }).isDisabled(), true);
    await page.evaluate(() => window.dependencyFixture.mount());
    await page.waitForFunction(() => window.dependencyFixture.calls.filter(x => x === "cache").length === 3);
    await page.evaluate(() => window.dependencyFixture.release());
    await page.getByRole("table").waitFor();
    await page.waitForFunction(() => !document.querySelector('[aria-busy="true"]'));
    assert.equal(await page.evaluate(() => window.dependencyFixture.calls.filter(x => x === "check").length), 1);
    assert.match(await page.getByRole("table").innerText(), /启动必需.*随包/s);
    assert.match(await page.getByLabel("独立环境记录").innerText(), /重启后启用/);
    assert.match(await page.getByLabel("独立环境记录").innerText(), /GPU 实际合成尚未验收/);
    assert.match(await page.getByLabel("独立环境记录").innerText(), /旧版 SoVITS CPU 兼容环境/);
    assert.equal(await page.getByRole("combobox").count(), 0);
    report.cases.push("explicit check is single-flight across remount and readiness is not inference");

    const failed = structuredClone(snapshot);
    failed.last_error = { attempted_at_ms: 1793872805000, code: "maintenance.dependencies.catalog_invalid" };
    await page.evaluate(value => window.dependencyFixture.setNext(value), failed);
    await page.getByRole("button", { name: "重新检查", exact: true }).click();
    await page.getByText("最近一次检查未完成，下方保留上次成功记录。").waitFor();
    assert.equal(await page.getByRole("table").count(), 1);
    await page.evaluate(() => window.dependencyFixture.mount());
    await page.waitForFunction(() => !document.querySelector('[aria-busy="true"]'));
    assert.equal(await page.evaluate(() => window.dependencyFixture.calls.filter(x => x === "check").length), 2);
    report.cases.push("failed manual check retains last success and is not retried on reopen");

    await page.getByRole("button", { name: "补全依赖", exact: true }).click();
    await page.getByText(/已打开独立依赖助手/).waitFor();
    const count = await page.evaluate(() => window.dependencyFixture.calls.length);
    await page.waitForTimeout(400);
    assert.equal(await page.evaluate(() => window.dependencyFixture.calls.length), count);
    assert.equal(await page.evaluate(() => window.dependencyFixture.calls.filter(x => x === "launch").length), 1);
    assert.deepEqual(await page.evaluate(() => window.dependencyFixture.launchedFamilies), ["shared-gpu"]);
    report.cases.push("launch is not installation success and starts no polling or scan");
    await page.screenshot({ path: resolve(output, "desktop.png"), fullPage: true });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({ path: resolve(output, "mobile.png"), fullPage: true });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await page.evaluate(() => window.dependencyFixture.rejectLaunch());
    await page.getByRole("button", { name: "补全依赖", exact: true }).click();
    await page.getByRole("alert").last().waitFor();
    assert.equal(await page.getByText(/已打开独立依赖助手/).count(), 0);
    assert.deepEqual(report.errors, []); assert.deepEqual(report.requests, []);
    report.status = "passed";
  } catch (error) {
    report.status = "failed"; report.failure = String(error);
    await page?.screenshot({ path: resolve(output, "failure.png"), fullPage: true }).catch(() => {});
    throw error;
  } finally {
    await browser?.close(); report.cleanup.browserClosed = !browser?.isConnected();
    await new Promise(done => server.close(done)); report.cleanup.serverClosed = true;
    await writeFile(resolve(output, "report.json"), JSON.stringify(report, null, 2));
  }
});
