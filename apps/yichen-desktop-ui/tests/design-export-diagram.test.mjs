import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { after } from "node:test";
import { fileURLToPath } from "node:url";
import { build, stop } from "esbuild";

after(() => stop());
const { outputFiles } = await build({
  stdin: { contents: `export { readDesignCopyBody } from './modules/conversation/design/design-export-content.ts';`,
    resolveDir: fileURLToPath(new URL("../src/", import.meta.url)), loader: "ts" },
  globalName: "diagramFixture", bundle: true, write: false, target: "es2022", platform: "browser", format: "iife",
  jsx: "automatic", loader: { ".css": "empty" }, define: { "process.env.NODE_ENV": '"production"' },
});
const code = outputFiles[0].text;
const body = (...views) => views.map(view => "```yc1\n" + JSON.stringify(view) + "\n```").join("\n\n");
const drawing = { type: "drawing", size: [240, 140], elements: [{ type: "circle", cx: 120, cy: 70, r: 34, fill: "blue" }] };
const func = { type: "function", expression: ["+", ["^", "x", 2], 1], domain: [-2, 3], range: [0, 12] };
const tree = { type: "tree", nodes: [{ label: "根枝75", children: [{ label: "小枝76", detail: "透气孔77",
  children: [{ label: "小枝76" }] }] }, { label: "另根78" }] };
const flow = { type: "flow", nodes: [["a", "进料85"], ["b", "复核86"], ["c", "备用87"]], edges: [["a", "b", "检收88"]] };
const network = { type: "network", nodes: [["m", "同名节点91"], ["n", "同名节点91"], ["o", "出口92"]], edges: [["m", "n", "协作93"]] };
const hiddenDrawing = { type: "drawing", size: [240.4, 140.1], elements: [{ ...drawing.elements[0], opacity: 0 }] };
const offCanvasDrawing = { ...drawing, elements: [{ ...drawing.elements[0], cx: 500 }] };
const denseTree = { type: "tree", nodes: Array.from({ length: 24 }, (_, i) => ({ label: `节点${i}`, detail: `说明${i}` })) };
const sourceLabel = '<img src="https://diagram-unexpected.invalid/label">';
const attackAsText = { ...drawing, elements: [...drawing.elements, { type: "text", x: 22, y: 124, text: sourceLabel }] };
const blockedPaint = { ...drawing, elements: [{ ...drawing.elements[0], fill: 'url(https://diagram-unexpected.invalid/fill)' }] };
const nonStatic = { type: "html", preview: "只保留预览", html: '<script>window.fixtureProgramRan = true</script>' };

test("static diagram projection preserves editable meaning with no canvas", async () => {
  const { readDesignCopyBody } = new Function(code + "\nreturn diagramFixture;")();
  const rows = view => view.data.rows.map(row => row.map(cell => cell.map(run => run.text).join("")));
  const views = readDesignCopyBody(body(drawing, func, tree, flow, network, {
    type: "function", expression: ["sqrt", "x"],
  }, { type: "drawing", duration: 1800, elements: [{ type: "path", commands: [["M", 1, 2], ["L", 7, 8]], stroke: "#ABC",
    motion: { translate: [20, 0], opacity: 0.5 } }] }, denseTree, attackAsText, blockedPaint, nonStatic))
    .map(block => block.views[0]);
  assert.deepEqual(rows(views[0]), [["画布", "240 × 140", ""], ["1 圆", "cx=120；cy=70；r=34", "填充=blue；描边=none；线宽=2；不透明度=1"]]);
  assert.deepEqual(rows(views[1]), [["表达式", "y = ((x ^ 2) + 1)"], ["横轴绘制区间 x", "[-2, 3]"], ["纵轴显示范围 y", "[0, 12]"]]);
  assert.deepEqual(rows(views[2]), [["1", "", "根枝75", ""], ["1.1", "1", "小枝76", "透气孔77"],
    ["1.1.1", "1.1", "小枝76", ""], ["2", "", "另根78", ""]]);
  assert.deepEqual(rows(views[3]).slice(-2), [["节点", "c", "备用87", ""], ["有向关系", "a → b", "进料85 → 复核86", "检收88"]]);
  assert.deepEqual(rows(views[4]).at(-1), ["无向关系", "m ↔ n", "同名节点91 ↔ 同名节点91", "协作93"]);
  assert.deepEqual(rows(views[5]).slice(1), [["横轴绘制区间 x", "[-5, 5]（默认）"], ["纵轴显示范围 y", "根据有限样本自动缩放（未指定）"]]);
  assert.match(rows(views[6])[0][1], /1800 ms.*起始帧/u);
  assert.equal(rows(views[6])[1][1], 'commands=[["M",1,2],["L",7,8]]');
  assert.deepEqual(rows(views[6]).at(-1), ["1 运动", "translate=[20,0]", "目标不透明度=0.5"]);
  assert.equal(rows(views[7]).length, 24);
  assert.equal(rows(views[8])[2][1].endsWith(sourceLabel), true);
  for (const view of views.slice(0, -2)) {
    assert.equal(typeof view.plot, "function");
    assert.equal(typeof view.picture, "function");
    assert.equal(await view.picture(), null);
  }
  for (const view of views.slice(-2)) {
    assert.equal(view.data, null);
    assert.equal(view.plot, null);
    assert.equal(view.picture, undefined);
  }
});

test("five known static views yield representative PNG pixels without mounting or loading content", {
  skip: !process.env.YICHEN_PLAYWRIGHT_PACKAGE || !process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
  timeout: 30_000,
}, async t => {
  assert.ok(process.env.YICHEN_ARTIFACT_OUTPUT, "Use the managed workspace_artifacts.py run wrapper");
  const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE);
  const browser = await chromium.launch({ executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH, headless: true,
    args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
  try {
    const context = await browser.newContext({ serviceWorkers: "block" });
    const stage = "https://design-diagram-fixture.invalid";
    const unexpected = [];
    await context.route("**/*", route => {
      const url = new URL(route.request().url());
      if (url.origin === stage && url.pathname === "/") return route.fulfill({
        contentType: "text/html",
        headers: { "Content-Security-Policy": "default-src 'none'; script-src 'self'; img-src data:; connect-src 'none'" },
        body: '<!doctype html><title>Static diagram fixture</title><script src="/fixture.js"></script>',
      });
      if (url.origin === stage && url.pathname === "/fixture.js") return route.fulfill({ contentType: "text/javascript", body: code });
      unexpected.push(url.href);
      return route.abort();
    });
    const page = await context.newPage();
    await page.goto(stage);
    const result = await page.evaluate(async source => {
      const before = document.body.innerHTML;
      const violations = [];
      document.addEventListener("securitypolicyviolation", event => violations.push(event.blockedURI));
      const report = [];
      for (const { views: [view] } of window.diagramFixture.readDesignCopyBody(source)) {
        const picture = await view.picture?.();
        if (!picture) { report.push(null); continue; }
        const image = new Image();
        image.src = picture.data;
        await image.decode();
        const canvas = document.createElement("canvas");
        canvas.width = image.naturalWidth;
        canvas.height = image.naturalHeight;
        const ctx = canvas.getContext("2d");
        ctx.drawImage(image, 0, 0);
        const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
        const counts = { ink: 0, blue: 0, teal: 0, edge: 0 };
        for (let i = 0; i < data.length; i += 4) {
          const r = data[i]; const g = data[i + 1]; const b = data[i + 2];
          if (Math.min(r, g, b) < 173) counts.ink++;
          if (r === 76 && g === 128 && b === 185) counts.blue++;
          if (r === 39 && g === 119 && b === 110) counts.teal++;
          if (r === 96 && g === 125 && b === 118) counts.edge++;
        }
        const center = [...ctx.getImageData(Math.floor(canvas.width / 2), Math.floor(canvas.height / 2), 1, 1).data];
        report.push({ width: picture.width, height: picture.height, natural: [canvas.width, canvas.height], counts, center });
      }
      return { report, violations, unchanged: before === document.body.innerHTML, programRan: !!window.fixtureProgramRan };
    }, body(drawing, func, tree, flow, network, attackAsText, hiddenDrawing, offCanvasDrawing, denseTree, blockedPaint, nonStatic));
    for (const sample of result.report.slice(0, 6)) {
      assert.ok(sample && sample.counts.ink > 100, JSON.stringify(result.report));
      assert.deepEqual([sample.width, sample.height], sample.natural);
      assert.ok(Math.max(...sample.natural) <= 1600);
    }
    assert.deepEqual(result.report[0].center, [76, 128, 185, 255]);
    assert.ok(result.report[0].counts.blue > 1000);
    assert.ok(result.report[1].counts.teal > 100);
    assert.ok(result.report[2].counts.teal > 100);
    assert.ok(result.report[3].counts.edge > 10);
    assert.ok(result.report[4].counts.edge > 10);
    assert.deepEqual(result.report.slice(6), [null, null, null, null, null]);
    assert.deepEqual(result.violations, []);
    assert.equal(result.unchanged, true);
    assert.equal(result.programRan, false);
    assert.deepEqual(unexpected, []);
    t.diagnostic(`PNG pixel counts for drawing/function/tree/flow/network: ${JSON.stringify(result.report.slice(0, 5).map(row => row.counts))}`);
  } finally {
    await browser.close();
  }
});
