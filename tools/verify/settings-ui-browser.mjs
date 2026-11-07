import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const output = resolve(root, ".tmp/settings-ui-browser");
const options = await createBuildOptions(output, {
  production: true,
  splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [
    resolve(
      root,
      "apps/yichen-desktop-ui/tests/fixtures/settings-ui-browser.tsx",
    ),
  ],
  outdir: undefined,
  outfile: resolve(output, "fixture.js"),
  splitting: false,
  write: false,
  minify: false,
});
const files = new Map(
  result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]),
);
const nativeRoot = resolve(root, "core/beichen_hub/native_ui");
const css = [];
for (const name of [
  "shell.css",
  "canvas.css",
  "components.css",
  "xingshi.css",
  "chat.css",
  "governance.css",
  "table-fields.css",
  "responsive.css",
  "v3.css",
])
  css.push(await readFile(resolve(nativeRoot, name), "utf8"));
const navigation = await readFile(resolve(nativeRoot, "navigation.js"), "utf8");
const bootstrap = await readFile(resolve(nativeRoot, "bootstrap.js"), "utf8");
const nativeHtml = `<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><style>${css.join("\n")}</style></head>
<body data-embedded="true"><header><div class="appHeaderInner"><nav></nav></div></header><main><div id="app"></div></main><script>
const app = document.getElementById('app');
const path = location.pathname.replace('/native', '');
const embedded = true, accessToken = 'fixture';
const escapeHtml = value => String(value).replaceAll('&', '&amp;').replaceAll('<', '&lt;');
${navigation}
let finishLoad;
async function renderFixture() {
  app.innerHTML = '<div class="pageShell"><h2>基础人格</h2><label>名称<input value="北辰"></label></div>';
  window.initialContent = app;
  await new Promise(resolve => { finishLoad = resolve; });
  if (new URLSearchParams(location.search).has('fail')) throw Error('fixture load failed');
}
window.finishLoad = () => finishLoad();
window.replaceContent = () => {
  app.innerHTML = '<div class="pageShell"><h2>已刷新</h2></div>';
  mountV3PageFrame();
};
function ensureV3RefreshToolbar() {}
const loadStatusOverview = renderFixture, loadErrorLog = renderFixture,
  loadPersonaV3 = renderFixture, loadForgeChannels = renderFixture,
  loadSequence = renderFixture, loadXingshiV2 = renderFixture,
  loadXingshiData = renderFixture, loadExternalFrameworkV3 = renderFixture,
  loadQQV3 = renderFixture, loadAutomation = renderFixture;
${bootstrap}
</script></body></html>`;
const server = createServer((request, response) => {
  const url = new URL(request.url, "http://127.0.0.1");
  const file = files.get(url.pathname.slice(1));
  response.setHeader(
    "Content-Type",
    file
      ? file.path.endsWith(".css")
        ? "text/css"
        : "text/javascript"
      : "text/html; charset=utf-8",
  );
  response.end(
    file?.contents ??
      (url.pathname.startsWith("/native/")
        ? nativeHtml
        : '<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>'),
  );
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  const page = await browser.newPage({
    viewport: { width: 1280, height: 850 },
  });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const base = `http://127.0.0.1:${server.address().port}`;
  const frame = page.frameLocator("iframe");
  const fit = async () => {
    assert.ok(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth + 1,
      ),
    );
    const tabs = await page.locator(".settings-tabs").boundingBox();
    const badge = await page.locator(".beichen-settings-badge").boundingBox();
    const iframe = await page.locator("iframe").boundingBox();
    const lastTab = await page
      .getByRole("button", { name: "北辰中枢", exact: true })
      .boundingBox();
    assert.ok(
      badge.y >= tabs.y && badge.y + badge.height <= tabs.y + tabs.height,
    );
    assert.ok(badge.x >= lastTab.x + lastTab.width);
    assert.ok(
      Math.abs(iframe.y - (tabs.y + tabs.height)) <= 1,
      "status must not create a row above the iframe",
    );
  };
  for (const width of [1280, 960, 620]) {
    await page.setViewportSize({ width, height: 850 });
    await page.goto(base);
    await frame.locator(".v3Directory").waitFor();
    await page.getByRole("status", { name: "运行正常", exact: true }).waitFor();
    await fit();
    const badgeStyle = await page
      .locator(".beichen-settings-badge")
      .evaluate((badge) => {
        const style = getComputedStyle(badge);
        return { color: style.color, border: style.borderTopWidth };
      });
    assert.deepEqual(badgeStyle, { color: "rgb(29, 111, 56)", border: "1px" });
    const before = await frame.locator("#app").boundingBox();
    await frame.locator("body").evaluate(() => window.finishLoad());
    await page.evaluate(() => new Promise(requestAnimationFrame));
    assert.deepEqual(await frame.locator("#app").boundingBox(), before);
    if (width === 1280) {
      assert.equal(
        (await frame.locator(".v3Directory").boundingBox()).width,
        180,
      );
      await mkdir(output, { recursive: true });
      await page.screenshot({ path: resolve(output, "settings-beichen.png") });
    }
    await frame.locator("body").evaluate(() => window.replaceContent());
    await frame.getByRole("heading", { name: "已刷新" }).waitFor();
    assert.equal(await frame.locator(".v3PageFrame").count(), 1);
    await page.getByLabel("运行控制", { exact: true }).click();
    assert.equal(
      await page
        .locator(".beichen-maintenance-menu > .beichen-settings-actions")
        .evaluate((menu) => getComputedStyle(menu).backgroundColor),
      "rgb(237, 242, 243)",
    );
    await page.getByRole("button", { name: "热重载", exact: true }).click();
    await page
      .locator('.beichen-settings-badge[data-tone="negative"]')
      .waitFor();
    assert.match(
      await page.locator(".beichen-settings-badge").getAttribute("title"),
      /beichen\.restart_failed/,
    );
    await fit();
    await page.getByRole("button", { name: "恢复模式", exact: true }).click();
    await page.getByRole("dialog", { name: "确认进入恢复模式" }).waitFor();
    await page.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(await page.getByRole("dialog").count(), 0);
    await page.getByRole("button", { name: "易辰框架", exact: true }).click();
    assert.equal(
      await page.locator(".beichen-settings-toolbar").count(),
      0,
      "portal must leave no status behind",
    );
    assert.equal(
      (await page.locator(".framework-settings-nav").boundingBox()).width,
      180,
    );
    if (width === 960)
      await page.screenshot({
        path: resolve(output, "settings-framework.png"),
      });
  }
  await page.setViewportSize({ width: 1280, height: 850 });
  for (const [path, view] of [
    ["settings", "basic-status"],
    ["hub", "persona-main"],
    ["channels", "model-home"],
    ["sequence", "sequence-home"],
    ["xingshi", "xingshi-overview"],
    ["onebot", "external-framework"],
    ["automation", "automation-system"],
  ]) {
    await page.goto(`${base}/native/${path}?v3=${view}`);
    await page.locator(".v3Directory").waitFor();
    assert.equal(await page.locator(".v3PageFrame").count(), 1);
    assert.ok(
      await page.evaluate(
        () =>
          document.querySelector(".v3PageContent") === window.initialContent,
      ),
    );
    await page.evaluate(() => window.finishLoad());
  }
  await page.goto(`${base}/native/hub?v3=persona-main&fail=1`);
  await page.locator(".v3Directory").waitFor();
  await page.evaluate(() => window.finishLoad());
  await page.getByText("fixture load failed", { exact: true }).waitFor();
  assert.equal(
    await page.locator(".v3Directory").count(),
    1,
    "failed content load must retain navigation",
  );
  assert.deepEqual(errors, []);
  console.log(
    "Settings browser checks passed: stable pending/completed/error frames, compact navigation, corner status, and portal cleanup at 1280/960/620.",
  );
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
