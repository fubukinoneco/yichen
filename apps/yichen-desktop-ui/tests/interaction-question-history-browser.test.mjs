import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_ARTIFACT_OUTPUT || ".tmp/interaction-question-history-browser");
const evidence = resolve(root, process.env.YICHEN_INTERACTION_EVIDENCE_ROOT || process.env.YICHEN_ARTIFACT_EVIDENCE || ".tmp/task13-interaction-history-dom");
const prompt = "请指定本次处理的目标文件";

test("real conversation DOM retains assistant questions after input, approval, history reload and replay, without duplicate controls", { timeout: 100_000 }, async () => {
  await mkdir(output, { recursive: true }); await mkdir(evidence, { recursive: true });
  await build({ absWorkingDir: root, bundle: true, jsx: "automatic", format: "esm", platform: "browser",
    define: { "process.env.NODE_ENV": '"test"' }, external: ["/brand/*"], loader: { ".css": "css", ".png": "dataurl" },
    entryPoints: ["apps/yichen-desktop-ui/tests/browser/interaction-question-history-harness.tsx"], outfile: resolve(output, "harness.js"),
    plugins: [{ name: "inline-css", setup(builder) {
      builder.onResolve({ filter: /\.css\?inline$/ }, async args => {
        const result = await builder.resolve(args.path.slice(0, -7), { resolveDir: args.resolveDir, kind: args.kind });
        return result.errors.length ? { errors: result.errors } : { path: result.path, namespace: "inline-css" };
      });
      builder.onLoad({ filter: /.*/, namespace: "inline-css" }, async args => ({ contents: `export default ${JSON.stringify(await readFile(args.path, "utf8"))}`, loader: "js" }));
    } }],
  });
  const server = createServer(async (request, response) => {
    try {
      const pathname = new URL(request.url, "http://fixture.invalid").pathname;
      if (pathname === "/") {
        response.setHeader("content-type", "text/html;charset=utf-8");
        response.end('<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (pathname === "/harness.js" || pathname === "/harness.css") {
        response.setHeader("content-type", pathname.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, pathname.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  let browser, page;
  const errors = [], scenarios = [];
  const countQuestion = async () => (await page.locator("body").innerText()).split(prompt).length - 1;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage(); page.setDefaultTimeout(10_000);
    page.on("pageerror", error => errors.push(error.message));
    const url = `http://127.0.0.1:${server.address().port}`;
    for (const [surface, kind, scenario] of [
      ["native", "input", "free"], ["native", "input", "choice"],
      ["native", "confirmation", "approve"], ["native", "confirmation", "reject"],
      ["native", "confirmation", "retry-approval"], ["remote", "input", "free"], ["remote", "confirmation", "approve"],
    ]) {
      await page.setViewportSize({ width: kind === "input" && scenario !== "choice" ? 1200 : 390, height: 844 });
      await page.goto(`${url}/?surface=${surface}&kind=${kind}&case=${scenario}`);
      await page.waitForFunction(text => document.body.textContent.includes(text), prompt);
      assert.equal(await countQuestion(), 1);
      const assistant = page.locator(surface === "native" ? '.ai-message[data-role="assistant"]' : '.conversation-module__message[data-self="false"]').filter({ hasText: prompt });
      assert.equal(await assistant.count(), 1, "question is normal assistant speech rather than a temporary control caption");
      let expectedNativeAnswer;
      if (surface === "native") {
        const system = page.locator(".ai-interaction-system");
        assert.equal(await system.textContent(), kind === "confirmation" ? "系统 · 等待审批" : "系统 · 等待补充");
        const bounds = await page.locator(".ai-interaction-request").boundingBox();
        const cancel = await page.getByTitle("取消当前任务", { exact: true }).boundingBox();
        assert.ok(bounds && cancel && cancel.y + cancel.height <= bounds.y + bounds.height, "ordinary controls fit without clipping");
      }
      await page.screenshot({ path: resolve(evidence, `${surface}-${kind}-${scenario}-waiting.png`), fullPage: true });
      if (surface === "native" && kind === "confirmation") {
        const decision = scenario === "reject" ? "rejected" : "accepted";
        const feedback = decision === "accepted" ? "请说明执行结果" : "选错了目录";
        const field = page.getByRole("textbox", { name: "理由或附言（可选）", exact: true });
        await field.fill(feedback);
        const button = page.getByTitle(decision === "accepted" ? "确认执行" : "拒绝本次操作", { exact: true });
        await button.click();
        if (scenario === "retry-approval") {
          await page.waitForSelector(".ai-conversation-error");
          assert.equal(await field.inputValue(), feedback, "known submit failure keeps the reason for an explicit retry");
          assert.equal(await button.isEnabled(), true);
          await button.click();
        }
        expectedNativeAnswer = { decision, feedback, text: `${decision === "accepted" ? "确认执行" : "拒绝执行"}：${feedback}` };
      } else if (kind === "confirmation") await page.getByRole("button", { name: "批准", exact: true }).click();
      else if (scenario === "choice") {
        await page.getByRole("textbox", { name: "对话输入", exact: true }).fill("稍后发送的草稿");
        await page.getByRole("button", { name: "B. 改用 Markdown", exact: true }).click();
        assert.equal(await page.getByRole("textbox", { name: "对话输入", exact: true }).inputValue(), "稍后发送的草稿");
        expectedNativeAnswer = { text: "改用 Markdown" };
      } else {
        if (surface === "native") assert.equal(await page.getByText("D. 自行填写", { exact: true }).count(), 1);
        await page.getByRole("textbox", { name: surface === "native" ? "对话输入" : "本次请求的补充信息", exact: true }).fill("报告.txt");
        await page.getByRole("button", { name: surface === "native" ? "发送消息" : "提交补充信息", exact: true }).click();
        expectedNativeAnswer = { text: "报告.txt" };
      }
      await page.waitForFunction(() => document.body.textContent.includes("已按回答继续"));
      assert.equal(await countQuestion(), 1);
      assert.equal(await page.locator(surface === "native" ? ".ai-interaction-request" : ".conversation-module__interaction").count(), 0);
      if (surface === "native") {
        assert.equal(await page.locator('.ai-message[data-role="user"][data-request-id="answer"]').count(), 1);
        assert.deepEqual(await page.evaluate(() => window.questionFixture.trace.at(-1)),
          { runId: "fixture-run", interactionId: "fixture-ask", ...expectedNativeAnswer });
        await page.evaluate(() => window.questionFixture.replay());
        assert.equal(await countQuestion(), 1);
        assert.equal(await page.locator(".ai-interaction-request").count(), 0);
      }
      await page.screenshot({ path: resolve(evidence, `${surface}-${kind}-${scenario}-answered.png`), fullPage: true });
      await page.reload();
      await page.waitForFunction(() => document.body.textContent.includes("已按回答继续"));
      assert.equal(await countQuestion(), 1);
      assert.equal(await page.locator(surface === "native" ? ".ai-interaction-request" : ".conversation-module__interaction").count(), 0);
      if (surface === "native") {
        const userMessage = page.locator('.ai-message[data-role="user"][data-request-id="answer"]');
        assert.ok((await userMessage.innerText()).includes(expectedNativeAnswer.text));
        assert.equal(await page.locator(".ai-interaction-system").count(), 0);
      }
      scenarios.push({ surface, kind, scenario, questionAfterAnswer: true, reloaded: true });
    }
    await page.goto(`${url}/?surface=remote&kind=input&legacy=1`);
    await page.waitForSelector(".conversation-module__interaction");
    assert.equal(await countQuestion(), 1, "legacy waiting data without a normal projected question retains readable context");
    await page.goto(`${url}/?surface=control&kind=input&reject=1`);
    const input = page.getByRole("textbox", { name: "本次请求的补充信息", exact: true });
    const submit = page.getByRole("button", { name: "提交补充信息", exact: true });
    await input.fill("保留的回答"); await submit.click();
    await page.waitForSelector("[role=alert]");
    assert.equal(await input.inputValue(), "保留的回答");
    assert.equal(await submit.isEnabled(), true);
    await submit.click();
    await page.waitForFunction(() => document.querySelector(".conversation-module__interaction textarea")?.disabled === true);
    await page.locator(".conversation-module__interaction form").dispatchEvent("submit");
    assert.equal(await page.evaluate(() => window.questionFixture.trace.length), 2, "known accepted answers are not sent again while an old run projection remains visible");
    assert.deepEqual(errors, []);
    await writeFile(resolve(evidence, "report.json"), JSON.stringify({ backend: "production-views-and-reducer-explicit-memory-ports-no-native-or-model-calls", scenarios,
      legacyContextPreserved: true, failedAnswerDraftPreserved: true, acceptedAnswerNotRepeated: true, errors }, null, 2));
  } catch (error) { if (page) await page.screenshot({ path: resolve(evidence, "failure.png"), fullPage: true }); throw error; }
  finally { await browser?.close(); await new Promise(done => server.close(done)); }
});
