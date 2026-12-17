import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";

const yc1 = (value) => ["```yc1", JSON.stringify(value), "```"].join("\n");
const displayed = [
  "**分组结果：**青组完成三项。",
  String.raw`计算：\(x^2+1\)。`,
  "| 小组 | 件数 |\n| --- | --- |\n| 蓝组 | 4 |",
  yc1({
    type: "bar",
    title: "练习件数",
    values: [
      ["青组", 3],
      ["蓝组", 4],
    ],
  }),
  yc1({
    type: "sum",
    title: "追加练习",
    inputs: [["青组", 3, 0, 10]],
    target: 7,
    unit: "件",
  }),
  yc1({
    type: "html",
    html: "<script>document.title='unexpected';</script>",
    preview: "外来程序静态说明",
  }),
  "![外部图](https://unexpected.invalid/missing.png)",
  yc1({ type: "media", ref: `att_${"f".repeat(32)}` }),
].join("\n\n");
const longPage = Array.from(
  { length: 32 },
  (_, i) => `项目 ${i + 1}：每组先观察记录，再逐个解释实际结果。`,
).join("\n\n");
const pages = [
  { title: "同伴练习", body: displayed },
  { title: "研究过程", body: `${longPage}\n\n全部复核完毕。` },
  { title: "归纳", body: "本轮复核要求写清证据。" },
];

const source = `
import { useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { DesignCanvas } from "./apps/yichen-desktop-ui/src/modules/conversation/design/design-canvas.js";
import "./apps/yichen-desktop-ui/src/design/tokens.css";
import "./apps/yichen-desktop-ui/src/modules/conversation/design/design-canvas.css";
const originals = ${JSON.stringify(pages)};
function Fixture() {
  const [format, setFormat] = useState("chat");
  const [spots, setSpots] = useState({});
  const [presenting, setPresenting] = useState(false);
  const [revised, setRevised] = useState(false);
  const ref = useRef(null);
  const pages = originals.map((original, index) => revised && index === 1
    ? { ...original, body: original.body + "\\n\\n增量正文。" } : { ...original });
  const file = { file_id: { chat: "a", docx: "b", pptx: "c" }[format].repeat(32), title: "同伴练习",
    format, pages, page_count: pages.length, revision: revised ? 2 : 1, updated_at_ms: 0 };
  window.designFixture = { switchTo: setFormat, show: setPresenting, update: () => setRevised(true) };
  return <main data-presenting={presenting}>
    <DesignCanvas file={file} page={spots[format] ?? 0} contentRef={ref} presenting={presenting}
      onPageChange={page => setSpots(old => ({ ...old, [format]: page }))}/>
    {!presenting && <textarea aria-label="独立输入" />}
  </main>;
}
createRoot(document.getElementById("root")).render(<Fixture />);
`;
const html = `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><title>Design fixture</title>
  <meta name="viewport" content="width=device-width, initial-scale=1"><link rel="icon" href="data:,">
  <link rel="stylesheet" href="/fixture.css"><style>
  body { margin:0; font:14px/1.5 system-ui; }
  main { height:100vh; display:grid; grid-template-columns:minmax(0,7fr) minmax(0,3fr); }
  main[data-presenting=true] { grid-template-columns:minmax(0,1fr); }
  textarea { min-width:0; }
  @media(max-width:600px) { main { grid-template-columns:minmax(0,1fr); grid-template-rows:minmax(0,1fr) auto; } }
</style></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>`;

const stage = "https://design-canvas-fixture.invalid";
const count = (page) => page.locator(".design-canvas__counter").textContent();
const tall = (node) => node.scrollHeight > node.clientHeight;
const aspect = (box, ratio) => Math.abs(box.width / box.height - ratio) < 0.008;
const paint = (page) =>
  page.evaluate(
    () =>
      new Promise((done) =>
        requestAnimationFrame(() => requestAnimationFrame(done)),
      ),
  );
const relativeReading = (viewport, index) =>
  viewport.evaluate((node, index) => {
    const section = node.querySelectorAll(".design-canvas__page")[index];
    return (node.scrollTop - section.offsetTop) / section.offsetHeight;
  }, index);

test("DesignCanvas reads committed copies in all three layouts without borrowing chat authority", {
  timeout: 45_000,
}, async () => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT;
  const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(
    scratch &&
      evidence &&
      basename(scratch) === "scratch" &&
      basename(evidence) === "evidence" &&
      dirname(scratch) === dirname(evidence) &&
      dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"),
    "Use python -B tools/dev/workspace_artifacts.py run -- node --test apps/yichen-desktop-ui/tests/design-canvas-browser.test.mjs",
  );
  const options = await createBuildOptions(scratch, {
    production: true,
    splitting: false,
    entryPointNames: [],
  });
  const output = await build({
    ...options,
    stdin: {
      contents: source,
      sourcefile: "fixture.tsx",
      loader: "tsx",
      resolveDir: root,
    },
    outfile: resolve(scratch, "fixture.js"),
    outdir: undefined,
    sourcemap: false,
    write: false,
    logLevel: "warning",
  });
  const assets = new Map(
    output.outputFiles.map((asset) => [
      `/${basename(asset.path)}`,
      asset.contents,
    ]),
  );
  const { chromium } = createRequire(import.meta.url)(
    process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
  );
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
    args: [
      "--disable-background-networking",
      "--no-proxy-server",
      "--host-resolver-rules=MAP * ~NOTFOUND",
    ],
  });
  try {
    const context = await browser.newContext({
      viewport: { width: 1240, height: 780 },
      serviceWorkers: "block",
    });
    const unexpected = [],
      errors = [],
      workers = [];
    await context.route("**/*", (route) => {
      const url = new URL(route.request().url());
      if (url.origin === stage && url.pathname === "/")
        return route.fulfill({
          contentType: "text/html; charset=utf-8",
          body: html,
          headers: {
            "Content-Security-Policy":
              "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; worker-src 'none'",
          },
        });
      const asset = url.origin === stage ? assets.get(url.pathname) : undefined;
      if (asset)
        return route.fulfill({
          body: Buffer.from(asset),
          contentType: url.pathname.endsWith(".css")
            ? "text/css"
            : "text/javascript",
        });
      unexpected.push(url.href);
      return route.abort();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(5_000);
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("worker", (worker) => workers.push(worker.url()));
    await page.goto(stage);
    const viewport = page.locator(".design-canvas__viewport");
    await page.locator(".design-canvas .yc-math math").waitFor();
    assert.equal(
      await page
        .locator(".design-canvas strong")
        .getByText("分组结果：", { exact: true })
        .count(),
      1,
    );
    assert.equal(
      await page.getByRole("cell", { name: "4", exact: true }).count(),
      1,
    );
    assert.equal(await page.locator("svg[data-expression-plot]").count(), 1);
    assert.equal(
      await page.getByText("外来程序静态说明", { exact: true }).count(),
      1,
    );
    assert.equal(
      await page.locator(".design-canvas img, .design-canvas iframe").count(),
      0,
    );
    assert.equal(
      await page.getByRole("button", { name: "隔离运行" }).count(),
      1,
    );
    assert.equal(await page.title(), "Design fixture");
    assert.equal(page.workers().length, 0);
    await page.screenshot({ path: resolve(evidence, "design-chat.png") });

    const score = page.getByRole("spinbutton", { name: "青组", exact: true });
    await score.fill("5");
    assert.match(
      await page
        .getByRole("group", { name: "追加练习" })
        .locator("output")
        .textContent(),
      /合计 5 件/u,
    );
    await score.press("ArrowRight");
    await page.getByRole("textbox", { name: "独立输入" }).press("ArrowRight");
    assert.equal(await count(page), "1 / 3");
    await viewport.press("ArrowRight");
    assert.equal(await count(page), "2 / 3");
    await viewport.evaluate((node) => {
      node.scrollTop += 180;
    });
    await paint(page);
    const position = await relativeReading(viewport, 1);
    assert.ok(position > 0.05);
    await page.getByRole("button", { name: "放大正文", exact: true }).click();
    await page.evaluate(() => window.designFixture.show(true));
    await page.waitForFunction(
      () =>
        document.querySelector(".design-canvas")?.dataset.presenting === "true",
    );
    assert.equal(await count(page), "2 / 3");
    assert.ok(Math.abs((await relativeReading(viewport, 1)) - position) < 0.03);
    await page.evaluate(() => window.designFixture.update());
    await page.getByText("增量正文。", { exact: true }).waitFor();
    assert.equal(await score.inputValue(), "5");

    await page.evaluate(() => {
      window.designFixture.show(false);
      window.designFixture.switchTo("docx");
    });
    await page.locator('.design-canvas[data-format="docx"]').waitFor();
    const cover = page.locator(".design-canvas__page").last();
    assert.ok(
      aspect(await cover.boundingBox(), 210 / 297),
      "a short paper page keeps A4 proportions",
    );
    await page.getByRole("button", { name: "下一页", exact: true }).click();
    const end = page.getByText("全部复核完毕。", { exact: true });
    await end.scrollIntoViewIfNeeded();
    const paper = await page
      .locator(".design-canvas__page")
      .nth(1)
      .boundingBox();
    const endBox = await end.boundingBox();
    assert.ok(
      endBox.y + endBox.height < paper.y + paper.height,
      "the long page grows to contain its final paragraph",
    );
    assert.ok(
      paper.y + paper.height < (await cover.boundingBox()).y,
      "neighboring paper pages never occlude a long paragraph",
    );
    assert.equal(await count(page), "2 / 3");
    await page.screenshot({ path: resolve(evidence, "design-paper.png") });

    await page.evaluate(() => window.designFixture.switchTo("pptx"));
    await page.locator('.design-canvas[data-format="pptx"]').waitFor();
    assert.ok(
      aspect(await viewport.boundingBox(), 16 / 9),
      "the stage fits a 16:9 slide",
    );
    await page.getByText("练习件数", { exact: true }).scrollIntoViewIfNeeded();
    await page
      .getByRole("group", { name: "练习件数", exact: true })
      .press("Shift+F10");
    await page.getByRole("menuitem", { name: "放大", exact: true }).click();
    const expanded = await page
      .locator('.yc-expression[data-expanded="true"]')
      .boundingBox();
    assert.ok(
      expanded.width > 1000 && expanded.height > 600,
      "stage sizing does not contain the expanded shared expression",
    );
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "下一页", exact: true }).click();
    assert.equal(await count(page), "2 / 3");
    assert.ok(
      await viewport.evaluate(tall),
      "long slides scroll instead of clipping",
    );
    await end.scrollIntoViewIfNeeded();
    await paint(page);
    const slideProgress = await viewport.evaluate(
      (node) => node.scrollTop / (node.scrollHeight - node.clientHeight),
    );
    assert.ok(slideProgress > 0.9);
    await page.setViewportSize({ width: 370, height: 730 });
    await paint(page);
    assert.ok(aspect(await viewport.boundingBox(), 16 / 9));
    assert.equal(await count(page), "2 / 3");
    assert.ok(
      Math.abs(
        (await viewport.evaluate(
          (node) => node.scrollTop / (node.scrollHeight - node.clientHeight),
        )) - slideProgress,
      ) < 0.03,
      "resizing a long slide preserves its reading position",
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      370,
    );
    await page.screenshot({
      path: resolve(evidence, "design-slide-narrow.png"),
    });
    await page.evaluate(() => window.designFixture.switchTo("chat"));
    await page.locator('.design-canvas[data-format="chat"]').waitFor();
    assert.equal(await count(page), "2 / 3");
    assert.equal(await page.title(), "Design fixture");
    assert.deepEqual(
      { unexpected, errors, workers },
      { unexpected: [], errors: [], workers: [] },
    );
  } finally {
    await browser.close();
  }
});
