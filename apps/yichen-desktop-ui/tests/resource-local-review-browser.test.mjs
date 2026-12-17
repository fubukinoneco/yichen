import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const origin = "http://resource-review-fixture.localhost";
const html = '<!doctype html><html lang="zh-CN"><meta charset="utf-8"><link rel="stylesheet" href="/harness.css"><div id="root"></div><script type="module" src="/harness.js"></script></html>';
const pendingName = "resource-content-review-pending";
const pale = { background: "rgb(255, 241, 194)", text: "rgb(59, 48, 14)" };

const style = async (button) => button.evaluate((element) => {
  const css = getComputedStyle(element);
  return {
    background: css.backgroundColor,
    text: css.color,
    animations: element.getAnimations().map((animation) => animation.animationName),
  };
});

test("the formal review tab steps for two seconds and clears after approval", { timeout: 30_000 }, async (t) => {
  const { outputFiles } = await build({
    absWorkingDir: root,
    entryPoints: ["apps/yichen-desktop-ui/tests/browser/resource-local-review-harness.tsx"],
    bundle: true, format: "esm", platform: "browser", jsx: "automatic", write: false,
    outfile: resolve(root, "harness.js"),
  });
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT ||
    resolve(homedir(), ".cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright");
  const { chromium } = await import(pathToFileURL(resolve(packageRoot, "index.mjs")).href);
  const executablePath = process.env.YICHEN_BROWSER_EXECUTABLE_PATH;
  const browser = await chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) });
  try {
    const context = await browser.newContext({ reducedMotion: "no-preference" });
    await context.route("**/*", (route) => {
      const { origin: requestedOrigin, pathname } = new URL(route.request().url());
      if (requestedOrigin !== origin) return route.abort();
      if (pathname === "/") return route.fulfill({ contentType: "text/html", body: html });
      const file = outputFiles.find(({ path }) => `/${basename(path)}` === pathname);
      return file ? route.fulfill({
        contentType: pathname.endsWith(".css") ? "text/css" : "text/javascript",
        body: file.text,
      }) : route.fulfill({ status: 404 });
    });
    const page = await context.newPage();
    page.setDefaultTimeout(8_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto(origin);
    await page.getByText("已发布的样本名称", { exact: true }).waitFor();
    const nav = page.getByRole("navigation", { name: "本地资源页面" });
    const review = nav.getByRole("button", { name: "资源审查表", exact: true });
    const pending = nav.locator('button[data-review-pending="true"]');
    assert.equal(await review.getAttribute("data-review-pending"), null);
    const ordinary = await style(review);
    assert.deepEqual(ordinary.animations, []);
    assert.notEqual(ordinary.background, pale.background);

    await page.evaluate(() => globalThis.deliverReviewFixtureCandidate());
    await page.getByRole("button", { name: "刷新索引资料", exact: true }).click();
    await pending.waitFor();
    const timeline = await review.evaluate(async (element, name) => {
      const animation = element.getAnimations().find((entry) => entry.animationName === name);
      if (!animation) throw new Error("Missing formal review CSS animation");
      animation.pause();
      await animation.ready;
      const { duration, delay, iterations } = animation.effect.getTiming();
      const samples = [0, 1_000, 1_999, 2_000, 3_000, 3_999, 4_000, 5_000].map((at) => {
        animation.currentTime = at;
        const css = getComputedStyle(element);
        return { at, background: css.backgroundColor, text: css.color };
      });
      return { duration, delay, repeats: iterations === Infinity, samples };
    }, pendingName);
    assert.equal(timeline.duration, 4_000);
    assert.equal(timeline.delay, -2_000);
    assert.equal(timeline.repeats, true);
    const { background: baseBackground, text: baseText } = ordinary;
    const base = { background: baseBackground, text: baseText };
    for (const { at, ...colors } of timeline.samples) {
      assert.deepEqual(colors, at % 4_000 < 2_000 ? pale : base, `computed colors at ${at} ms`);
    }

    await page.emulateMedia({ reducedMotion: "reduce" });
    assert.equal(await review.getAttribute("data-review-pending"), "true");
    const reduced = await style(review);
    assert.deepEqual(reduced, { ...pale, animations: [] });
    await review.click();
    await page.getByRole("checkbox", { name: /^选择待审项 /u }).check();
    await page.getByRole("button", { name: "批准所选", exact: true }).click();
    await pending.waitFor({ state: "detached" });
    assert.equal(await review.getAttribute("aria-describedby"), null);
    await page.getByRole("button", { name: "返回索引表", exact: true }).click();
    await page.getByText("待审的样本名称", { exact: true }).waitFor();
    const clearedReduced = await style(review);
    assert.deepEqual(clearedReduced, ordinary);
    await page.emulateMedia({ reducedMotion: "no-preference" });
    const cleared = await style(review);
    assert.deepEqual(cleared, ordinary);
    assert.deepEqual(errors, []);

    const evidence = { ordinary, timeline, reduced, clearedReduced, cleared };
    const output = process.env.YICHEN_ARTIFACT_EVIDENCE;
    if (output) await writeFile(resolve(output, "resource-review-animation.json"), JSON.stringify(evidence, null, 2) + "\n");
    t.diagnostic(JSON.stringify(evidence));
  } finally {
    await browser.close();
  }
});
