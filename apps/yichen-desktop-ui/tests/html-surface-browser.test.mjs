import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";

const root = resolve(import.meta.dirname, "../../..");
const stage = "https://html-surface-fixture.invalid";
const fixture = `
  import { StrictMode, useState } from "react";
  import { createRoot } from "react-dom/client";
  import { HtmlSurface } from "./apps/yichen-desktop-ui/src/ai/expression/html-surface.js";
  const qa = window.surfaceQa = { events: [], failures: 0 };
  function App() {
    const [run, setRun] = useState({ frame: null, key: 0 });
    qa.render = (frame, reset = false) => setRun(previous => ({ frame, key: previous.key + Number(reset) }));
    return run.frame && <HtmlSurface key={run.key} frame={run.frame} onEvent={event => qa.events.push(event)} onError={() => { qa.failures++; }} />;
  }
  createRoot(document.getElementById("root")).render(<StrictMode><App /></StrictMode>);
`;

const node = (id, tag, attrs = {}, children = [], state = {}) => ({ id, tag, attrs, children, ...state });
const blobRevoked = (url) => new Promise((resolve) => {
  const probe = new (document.querySelector("iframe").contentWindow.Image)();
  probe.onload = () => resolve(false);
  probe.onerror = () => resolve(true);
  probe.src = url;
});
function payload(value = "start") {
  return {
    root: node(1, "body", { class: "fixture-body" }, [
      node(2, "form", { id: "sheet", class: "box", action: "/never-submit", enctype: "multipart/form-data" }, [
        node(3, "input", { id: "entry", "aria-label": "Try typing", autocomplete: "name", oninput: "ignored" }, [], { value }),
        node(4, "button", { id: "send", type: "submit", formaction: "/never-submit" }, ["Submit value"]),
        node(5, "input", { id: "check", type: "checkbox" }, [], { checked: false }),
        node(6, "label", { for: "check" }, ["Toggle"]),
        node(7, "input", { id: "no-files", type: "file" }),
      ]),
      node(8, "canvas", { id: "plot", width: "160", height: "96", style: "width:80px;height:48px;background-image:url('/never-inline')" }, [],
        { canvas: [["set", "fillStyle", "#ad265e"], ["fillRect", 0, 0, 160, 96]] }),
      node(9, "svg", { id: "plot-svg", width: "160", height: "24", viewbox: "0 0 160 24" }, [
        node(10, "path", { d: "M0 0 H160 V24 H0 Z", fill: "#2563eb" }),
        node(11, "foreignObject", {}, [node(12, "img", { src: "/never-svg-foreign" })]),
        node(13, "use", { href: "/never-svg#remote" }),
      ]),
      node(14, "a", { id: "no-navigation", href: "/never-link", download: "", target: "_blank" }, ["Ordinary text"]),
      node(15, "code", { id: "literal" }, ["<em>Literal markup</em>"]),
      node(16, "script", {}, ["document.body.dataset.code = 'unexpected'"]),
      node(17, "img", { src: "/never-image" }),
      node(18, "iframe", { src: "/never-frame", srcdoc: "<p>ignored</p>" }),
    ]),
    styles: [
      "@import url('/never-import'); :root { --ink:#16243b; } .box { color:var(--ink); display:grid; gap:5px;"
        + " padding:9px; background:#edf3fd url('/never-rule'); } #literal { color:rgb(19,111,78); }"
        + " @media (max-width: 500px) { .box { padding:3px; } }",
    ],
  };
}

test("HTML surface in Chromium with the production desktop CSP", { timeout: 60_000 }, async (t) => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT;
  const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(scratch && evidence && basename(scratch) === "scratch" && basename(evidence) === "evidence" &&
    dirname(scratch) === dirname(evidence) && dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"),
  "Use python -B tools/dev/workspace_artifacts.py run -- node --test apps/yichen-desktop-ui/tests/html-surface-browser.test.mjs");
  const desktop = JSON.parse(await readFile(resolve(root, "apps/yichen-desktop/src-tauri/tauri.conf.json"), "utf8"));
  const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  const bundle = await build({ stdin: { contents: fixture, sourcefile: "fixture.tsx", loader: "tsx", resolveDir: root },
    outfile: resolve(scratch, "fixture.js"), bundle: true, format: "esm", target: "chrome105", jsx: "automatic", write: false });
  const report = { runtime: "Synthetic React fixture, not Yichen WebView2 or an installed release", cases: {} };
  let browser;
  try {
    browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
      args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
    report.browser = browser.version();
    for (const [name, viewport] of [["desktop", { width: 1280, height: 940 }], ["narrow", { width: 360, height: 760 }]]) {
      await t.test(name, async () => {
        const context = await browser.newContext({ viewport, serviceWorkers: "block" });
        const observed = { viewport, requests: [], errors: [], blocks: [] };
        report.cases[name] = observed;
        await context.route("**/*", async (route) => {
          const url = new URL(route.request().url());
          if (url.origin === stage && url.pathname === "/") return route.fulfill({
            contentType: "text/html; charset=utf-8", headers: { "Content-Security-Policy": desktop.app.security.csp },
            body: '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><div id="root"></div><script type="module" src="/fixture.js"></script>',
          });
          if (url.origin === stage && url.pathname === "/fixture.js") return route.fulfill({
            contentType: "text/javascript", body: Buffer.from(bundle.outputFiles[0].contents),
          });
          observed.requests.push(url.href);
          return route.abort();
        });
        const page = await context.newPage();
        page.setDefaultTimeout(8_000);
        page.on("pageerror", (error) => observed.errors.push(error.message));
        page.on("console", (entry) => { if (entry.type() === "error") observed.blocks.push(entry.text()); });
        try {
          await page.goto(stage);
          await page.waitForFunction(() => typeof window.surfaceQa?.render === "function");
          await page.evaluate((value) => window.surfaceQa.render(value), payload());
          const frame = page.frameLocator("iframe");
          const input = frame.getByRole("textbox", { name: "Try typing" });
          await input.waitFor();
          assert.equal(await page.locator("iframe").getAttribute("sandbox"), "allow-same-origin");
          assert.equal(await page.locator("iframe").getAttribute("srcdoc").then((src) => src.includes("Literal markup")), false);
          assert.equal(await frame.locator("#literal").textContent(), "<em>Literal markup</em>");
          assert.equal(await frame.locator("#literal > em, script, img:not(#plot > img), iframe, foreignObject, use, [href], [action], [onsubmit], [oninput], [formaction], [target], [download], [src]:not(#plot > img)").count(), 0);
          assert.equal(await frame.locator("#no-files").isDisabled(), true);
          assert.equal(await input.getAttribute("autocomplete"), "off");
          assert.equal(await frame.locator("#sheet").evaluate((item) => getComputedStyle(item).padding), name === "narrow" ? "3px" : "9px");
          assert.equal(await frame.locator("#sheet").evaluate((item) => getComputedStyle(item).color), "rgb(22, 36, 59)");
          assert.equal(await frame.locator("#sheet").evaluate((item) => getComputedStyle(item).backgroundImage), "none");
          assert.equal(await frame.locator("#plot").evaluate((item) => getComputedStyle(item).backgroundImage), "none");
          const image = frame.locator("#plot > img");
          await image.waitFor();
          await page.waitForFunction(() => {
            const item = document.querySelector("iframe").contentDocument.querySelector("#plot > img");
            return item?.complete && item.naturalWidth === 160;
          });
          const before = await image.getAttribute("src");
          assert.match(before, /^blob:/u);
          assert.equal(await frame.locator("path").evaluate((item) => item.getBBox().width), 160);
          assert.equal(await frame.locator("path").evaluate((item) => getComputedStyle(item).fill), "rgb(37, 99, 235)");
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth === innerWidth), true);

          await input.fill("typed");
          await input.press("ArrowLeft");
          const snapshot = payload("typed");
          snapshot.root.children[0] = node(20, "section", { id: "new-parent" }, [snapshot.root.children[0]]);
          snapshot.root.children[1].canvas.push(["set", "fillStyle", "#3173a1"], ["fillRect", 0, 0, 9, 9]);
          await page.evaluate((value) => window.surfaceQa.render(value), snapshot);
          await frame.locator("#new-parent > #sheet").waitFor();
          await page.waitForFunction((old) => {
            const item = document.querySelector("iframe").contentDocument.querySelector("#plot > img");
            return item?.currentSrc !== old && item?.complete && item.naturalWidth === 160;
          }, before);
          observed.focus = await input.evaluate((item) => ({
            focused: item.ownerDocument.activeElement === item, selection: item.selectionStart, value: item.value,
          }));
          assert.deepEqual(observed.focus, { focused: true, selection: 4, value: "typed" });
          observed.canvas = await frame.locator("#plot").evaluate((plot) => {
            const ctx = plot.getContext("2d");
            return [Array.from(ctx.getImageData(3, 3, 1, 1).data), Array.from(ctx.getImageData(15, 15, 1, 1).data)];
          });
          assert.deepEqual(observed.canvas, [[49, 115, 161, 255], [173, 38, 94, 255]]);
          observed.displayed = await page.evaluate(async (screenshot) => {
            const bytes = Uint8Array.from(atob(screenshot), (character) => character.charCodeAt(0));
            const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
            const copy = document.createElement("canvas");
            copy.width = bitmap.width;
            copy.height = bitmap.height;
            const context = copy.getContext("2d");
            context.drawImage(bitmap, 0, 0);
            bitmap.close();
            return { width: copy.width, height: copy.height, pixel: Array.from(context.getImageData(18, 14, 1, 1).data) };
          }, (await image.screenshot()).toString("base64"));
          observed.canvasBox = await image.evaluate((item) => {
            const { width, height } = item.getBoundingClientRect();
            return [width, height];
          });
          assert.deepEqual(observed.canvasBox, [80, 48]);
          assert.ok(Math.abs(observed.displayed.width - 80) <= 1 && Math.abs(observed.displayed.height - 48) <= 1);
          assert.deepEqual(observed.displayed.pixel, [173, 38, 94, 255]);
          assert.equal(await page.evaluate(blobRevoked, before), true);
          await frame.locator("#plot").click({ position: { x: 18, y: 14 } });
          await frame.locator("#send").click();
          await frame.getByText("Toggle", { exact: true }).click();
          assert.equal(await frame.locator("#check").isChecked(), true);
          await frame.getByText("Ordinary text", { exact: true }).click();
          await input.press("Enter");
          const rejected = await input.evaluate((item) => ["paste", "drop", "copy", "cut", "contextmenu"].every((type) =>
            !item.dispatchEvent(new item.ownerDocument.defaultView.Event(type, { bubbles: true, cancelable: true }))));
          assert.equal(rejected, true);
          observed.events = await page.evaluate(() => window.surfaceQa.events);
          assert.ok(observed.events.some((event) => event.id === 3 && event.type === "input" && event.value === "typed"));
          assert.ok(observed.events.some((event) => event.id === 3 && event.type === "keydown" && event.key === "Enter"));
          assert.ok(observed.events.some((event) => event.id === 5 && event.type === "click" && event.checked === true));
          assert.ok(observed.events.some((event) => event.id === 8 && event.type === "click" &&
            Math.abs(event.x - 36) <= 2 && Math.abs(event.y - 28) <= 2));
          assert.ok(observed.events.every((event) => Object.keys(event).every((key) =>
            ["id", "type", "value", "checked", "key", "x", "y", "buttons"].includes(key))));
          assert.equal(await frame.locator("html").evaluate((item) => item.ownerDocument.URL), "about:srcdoc");
          assert.equal(context.pages().length, 1);
          assert.equal(await page.evaluate(() => window.surfaceQa.failures), 0);
          await page.screenshot({ path: resolve(evidence, `html-surface-${name}.png`) });

          // Test the native sandbox/CSP independently, not just that our whitelist dropped unsafe nodes.
          await frame.locator("body").evaluate((item) => {
            const doc = item.ownerDocument;
            const script = doc.createElement("script");
            script.textContent = "document.body.dataset.unexpectedScript = 'ran'";
            const image = doc.createElement("img");
            image.id = "native-policy-probe";
            image.src = "/never-csp";
            item.append(script, image);
          });
          await page.waitForFunction(() => document.querySelector("iframe").contentDocument.querySelector("#native-policy-probe").complete);
          assert.equal(await frame.locator("body").getAttribute("data-unexpected-script"), null);
          assert.deepEqual(observed.requests, []);

          const finalBitmap = await image.getAttribute("src");
          const invalid = payload();
          if (name === "desktop") invalid.root.children[0].children.push(node(3, "span", {}, ["Duplicate id"]));
          if (name === "narrow") invalid.root.children[1].canvas = Array.from({ length: 200 }, () => ["fillRect", 0, 0, Infinity, 20]);
          await page.evaluate((value) => window.surfaceQa.render(value), invalid);
          await page.waitForFunction(() => window.surfaceQa.failures === 1);
          assert.equal(await frame.locator("body").textContent(), "");
          assert.equal(await frame.locator("body").getAttribute("class"), null);
          assert.equal(await page.evaluate(blobRevoked, finalBitmap), true);
          const overBudget = { root: node(1, "body", {}, Array.from({ length: 9 }, (_, i) =>
            node(2 + i, "canvas", { width: "1", height: "1" }, [], { canvas: [["fillRect", 0, 0, 1, 1]] }))), styles: [] };
          await page.evaluate((value) => window.surfaceQa.render(value, true), overBudget);
          await page.waitForFunction(() => window.surfaceQa.failures === 2);
          assert.equal(await frame.locator("canvas").count(), 0);
          assert.deepEqual(observed.requests, []);
          assert.deepEqual(observed.errors, []);
        } catch (error) {
          observed.failure = String(error);
          observed.frameState = await page.evaluate(() => {
            const doc = document.querySelector("iframe")?.contentDocument;
            return { failures: window.surfaceQa?.failures, url: doc?.URL, ready: doc?.readyState, children: doc?.body?.childElementCount };
          }).catch(() => null);
          await page.screenshot({ path: resolve(evidence, `html-surface-${name}-failure.png`), timeout: 2_500 }).catch(() => {});
          throw error;
        } finally { await context.close(); }
      });
    }
  } finally {
    await browser?.close();
    await writeFile(resolve(evidence, "html-surface-browser.json"), JSON.stringify(report, null, 2));
  }
});
