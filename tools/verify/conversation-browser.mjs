import assert from "node:assert/strict";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { mkdir } from "node:fs/promises";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";
import {
  verifyNetworkConversation,
  verifyNetworkDeliveryAndSend,
} from "./network-conversation-browser-checks.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const delivery = process.argv.includes("--network-delivery");
const network = delivery || process.argv.includes("--network");
const evidenceRoot = resolve(root, process.env.YICHEN_CONVERSATION_EVIDENCE_ROOT ?? ".tmp");
await mkdir(evidenceRoot, { recursive: !process.env.YICHEN_CONVERSATION_EVIDENCE_ROOT });
const options = await createBuildOptions(
  resolve(root, ".tmp/conversation-browser"),
  {
    production: true,
    entryPointNames: ["main"],
    splitting: false,
  },
);
const result = await build({
  ...options,
  entryPoints: [
    resolve(
      root,
      `apps/yichen-desktop-ui/tests/fixtures/${network ? "network-conversation-browser" : "conversation-browser"}.tsx`,
    ),
  ],
  outfile: resolve(root, ".tmp/conversation-browser/fixture.js"),
  outdir: undefined,
  splitting: false,
  write: false,
  minify: false,
});
const files = new Map(
  result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]),
);
const server = createServer((request, response) => {
  const name = request.url?.slice(1);
  const file = files.get(name);
  if (file !== undefined) {
    response.setHeader(
      "Content-Type",
      name.endsWith(".css") ? "text/css" : "text/javascript",
    );
    response.end(file.contents);
  } else if (request.url === "/") {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(
      '<!doctype html><html><head><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>',
    );
  } else {
    response.writeHead(404).end();
  }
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
    viewport: { width: 1000, height: 750 },
  });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  if (network) {
    if (delivery) await verifyNetworkDeliveryAndSend(page);
    else await verifyNetworkConversation(page);
  } else {
    await page.waitForFunction(() =>
      window.conversationTest?.visibleScopes.includes("owner"),
    );
    const action = async (value) => {
      await page.evaluate(
        (next) => window.conversationTest.dispatch(next),
        value,
      );
      await page.evaluate(
        () =>
          new Promise((done) =>
            requestAnimationFrame(() => requestAnimationFrame(done)),
          ),
      );
    };
    const update = (requestId, kind, fields = {}) => ({
      type: "ai.conversation_update",
      update: {
        request_id: requestId,
        sidecar_sequence: null,
        kind,
        text: null,
        code: null,
        attachment: null,
        progress: null,
        interaction: null,
        ...fields,
      },
    });
    const start = (requestId) => ({
      type: "ai.request_started",
      requestId,
      sessionId: "desktop-conversation",
      text: requestId,
      attachments: [],
    });
    const atBottom = async () => {
      await page.waitForFunction(() => {
        const view = document.querySelector(".ai-conversation");
        return (
          view !== null &&
          view.scrollHeight - view.scrollTop - view.clientHeight < 3
        );
      });
    };
    await action(start("old"));
    await action(update("old", "started"));
    await action(
      update("old", "delta", { text: "Visible text. ".repeat(160) }),
    );
    await atBottom();
    await action(start("next"));
    await action(
      update("old", "delta", { text: " Continued old text. ".repeat(100) }),
    );
    await atBottom();
    assert.ok(
      await page
        .locator('.ai-message[data-request-id="old"][data-role="assistant"]')
        .allTextContents()
        .then((texts) => texts.some((text) => text.includes("Continued old text"))),
    );
    const liveOrder = await page.locator(".ai-message").evaluateAll((messages) =>
      messages.map((message) => ({
        id: message.dataset.messageId,
        text: message.textContent,
      })),
    );
    assert.ok(
      liveOrder.findIndex((message) => message.id === "next:user") <
        liveOrder.findIndex((message) => message.text.includes("Continued old text")),
      "output received after user insertion must stay below that user message",
    );
    await page.locator(".ai-conversation").evaluate((view) => {
      view.scrollTop = 0;
      view.dispatchEvent(new Event("scroll", { bubbles: true }));
    });
    await action(
      update("old", "delta", { text: " Additional text below. ".repeat(50) }),
    );
    assert.ok(
      await page
        .locator(".ai-conversation")
        .evaluate((view) => view.scrollTop < 3),
      "reading older text must not be pulled to the bottom",
    );
    const oldTop = await page
      .locator('[data-message-id="old:user"]')
      .evaluate((view) => view.getBoundingClientRect().top);
    await page.getByRole("button", { name: "加载更早的 30 条" }).click();
    await page.waitForSelector('[data-message-id="earlier:assistant"]');
    const preservedTop = await page
      .locator('[data-message-id="old:user"]')
      .evaluate((view) => view.getBoundingClientRect().top);
    assert.ok(
      Math.abs(oldTop - preservedTop) < 3,
      "prepending history must preserve the old message's screen position",
    );
    await page.locator(".ai-conversation").evaluate((view) => {
      view.scrollTop = view.scrollHeight;
      view.dispatchEvent(new Event("scroll", { bubbles: true }));
    });
    await action(update("old", "completed"));
    await action(update("next", "started"));
    await action(update("next", "delta", { text: "New reply. ".repeat(100) }));
    await action(
      update("next", "delta", { text: " Continued newest reply. ".repeat(70) }),
    );
    await atBottom();
    await page.evaluate(() => window.conversationTest.setActive(false));
    await page.waitForFunction(
      () => window.conversationTest.visibleScopes.length === 0,
    );
    await page.evaluate(() => window.conversationTest.setActive(true));
    await page.waitForFunction(() =>
      window.conversationTest.visibleScopes.includes("owner"),
    );
    await action(update("next", "status", {
      progress: { item_id: "next:read", kind: "tool_result", state: "completed", label: "Read complete", detail: null },
    }));
    const replyParagraphs = page.locator('[data-message-id="next:assistant"] > p');
    const previousParagraphs = await replyParagraphs.count();
    await action(update("next", "delta", { text: "\n" }));
    await action(update("next", "delta", { text: "\n" }));
    assert.equal(await replyParagraphs.count(), previousParagraphs, "blank stream chunks must not create empty bubbles");
    const body = "Checking the next record.\n\n    Keep this indented paragraph.";
    await action(update("next", "delta", { text: body }));
    assert.equal(await replyParagraphs.last().textContent(), body);
    const inset = await replyParagraphs.last().evaluate((paragraph) => {
      const range = document.createRange();
      range.setStart(paragraph.firstChild, 0);
      range.setEnd(paragraph.firstChild, 1);
      const style = getComputedStyle(paragraph);
      return {
        actual: range.getBoundingClientRect().top - paragraph.getBoundingClientRect().top,
        padding: parseFloat(style.paddingTop), lineHeight: parseFloat(style.lineHeight),
      };
    });
    assert.ok(inset.actual >= inset.padding && inset.actual < inset.padding + inset.lineHeight,
      "the first glyph must occupy the first line, not follow blank lines");
    await action(update("next", "completed"));
    await action(start("failed-first"));
    await action(update("failed-first", "failed", {
      code: "beichen.model_route_unavailable",
    }));
    await action(start("success-second"));
    await action(update("success-second", "started"));
    await action(update("success-second", "delta", { text: "Successful reply." }));
    await action(update("success-second", "completed"));
    const beforeSync = await page.locator(".ai-message").evaluateAll((messages) =>
      messages.map((message) => message.dataset.messageId),
    );
    await action({
      type: "ai.history_messages_synced",
      sessionId: "desktop-conversation",
      messages: [
        { id: "success-second:user", requestId: "success-second", role: "user",
          blocks: [{ kind: "text", text: "success-second" }], attachments: [], createdAtUnixMs: 200 },
        { id: "success-second:assistant", requestId: "success-second", role: "assistant",
          blocks: [{ kind: "text", text: "Successful reply." }], attachments: [], createdAtUnixMs: 201 },
      ],
    });
    assert.deepEqual(
      await page.locator(".ai-message").evaluateAll((messages) =>
        messages.map((message) => message.dataset.messageId)),
      beforeSync,
      "history backfill must not move the earlier failure or live timeline fragments",
    );
    await action(start("tool-timeline"));
    await action(update("tool-timeline", "started", { sidecar_sequence: 1 }));
    const toolCall = update("tool-timeline", "status", {
      sidecar_sequence: 2,
      progress: { item_id: "timeline:tool-1", kind: "tool_call", state: "running",
        label: "First tool started", detail: "first.tool" },
    });
    await action(toolCall);
    assert.ok(await page.getByText("First tool started", { exact: true }).isVisible(),
      "progress must be visible while the tool is still running");
    await action(start("user-insertion"));
    const secondTool = update("tool-timeline", "status", {
      sidecar_sequence: 3,
      progress: { item_id: "timeline:tool-2", kind: "tool_call", state: "running",
        label: "Second tool started", detail: "second.tool" },
    });
    await action(secondTool);
    const output = update("tool-timeline", "delta", {
      sidecar_sequence: 4, text: "Reply after the insertion.",
    });
    await action(output);
    const beforeReplay = await page.locator(".ai-message").allTextContents();
    const insertionIndex = beforeReplay.findIndex((text) => text.includes("user-insertion"));
    assert.ok(insertionIndex >= 0 && insertionIndex <
      beforeReplay.findIndex((text) => text.includes("Second tool started")));
    assert.ok(insertionIndex < beforeReplay.findIndex((text) => text.includes("Reply after the insertion.")));
    await action({
      type: "ai.terminal_delivery_received",
      delivery: { delivery_id: "tool-timeline", session_id: "desktop-conversation",
        user_text: "tool-timeline", attachments: [], created_at_unix_ms: 300,
        updates: [update("tool-timeline", "started", { sidecar_sequence: 1 }).update,
          toolCall.update, secondTool.update, output.update,
          update("tool-timeline", "completed", { sidecar_sequence: 5 }).update] },
    });
    const replayTexts = await page.locator(".ai-message").allTextContents();
    assert.equal(replayTexts.filter((text) => text.includes("Reply after the insertion.")).length, 1);
    assert.ok(replayTexts.findIndex((text) => text.includes("user-insertion")) <
      replayTexts.findIndex((text) => text.includes("Reply after the insertion.")));
    assert.equal(await page.getByText("处理过程", { exact: true }).count(), 0,
      "actual progress entries must replace the generic enclosing processing box");
    const reasoningText = "Provider-returned reply reasoning for debugging only.";
    const reasoningProgress = {
      id: "reasoning:reply-invocation", kind: "thinking", state: "completed",
      label: "CoT", detail: null,
      reasoning: { text: reasoningText, invocation_id: "reply-invocation", scope: "reply",
        tool_call_ids: [], observed_at_unix_ms: 301, truncated: false },
    };
    await action({
      type: "ai.history_messages_synced", sessionId: "desktop-conversation", cotEnabled: true,
      messages: [{ id: "tool-timeline:assistant", requestId: "tool-timeline", role: "assistant",
        attachments: [], createdAtUnixMs: 300,
        blocks: [{ kind: "progress", progress: reasoningProgress },
          { kind: "text", text: "Reply after the insertion." }] }],
    });
    const reasoning = page.getByText(reasoningText, { exact: true });
    await reasoning.evaluate((element) => {
      const group = element.closest("details");
      if (group) group.open = true;
    });
    assert.ok(await reasoning.isVisible());
    assert.equal(await page.locator(".ai-message > p").filter({hasText:reasoningText}).count(), 0,
      "CoT debug data must not become assistant body text");
    const paragraphSize = await page.getByText("Reply after the insertion.", {exact:true})
      .evaluate((element) => Number.parseFloat(getComputedStyle(element).fontSize));
    const reasoningSize = await reasoning.evaluate((element) =>
      Number.parseFloat(getComputedStyle(element).fontSize));
    assert.ok(reasoningSize < paragraphSize, "debug reasoning uses smaller process typography");
    const bodyBeforeDebugOff = await page.locator(".ai-message > p").allTextContents();
    await action(update("tool-timeline", "status", { cot_enabled: false }));
    assert.equal(await reasoning.count(), 0, "closing debug view removes supplemental CoT");
    assert.deepEqual(await page.locator(".ai-message > p").allTextContents(), bodyBeforeDebugOff,
      "debug view toggling must not alter normal assistant output");
    await action({
      type: "ai.history_messages_synced", sessionId: "desktop-conversation",
      messages: [{ id: "disclosure:assistant", requestId: "disclosure", role: "assistant",
        attachments: [], createdAtUnixMs: 400,
        blocks: ["First completed tool", "Second completed tool"].map((label, index) => ({
          kind: "progress", progress: { id: `disclosure:${index}`, kind: "tool_call",
            state: "completed", label, detail: null },
        })) }],
    });
    const group = page.locator('.ai-progress-block').filter({ hasText: 'First completed tool' });
    const arrow = group.locator('.ai-progress-disclosure');
    assert.equal(await group.evaluate((element) => element.open), false);
    const closedTransform = await arrow.evaluate((element) => getComputedStyle(element).transform);
    const distance = await arrow.evaluate((element) => {
      const range = document.createRange();
      range.selectNodeContents(element.previousSibling);
      return element.getBoundingClientRect().left - range.getBoundingClientRect().right;
    });
    assert.ok(distance >= 0 && distance < 12, "disclosure follows the label");
    await group.locator('summary').click();
    assert.equal(await group.evaluate((element) => element.open), true);
    assert.equal(await arrow.evaluate((element) => getComputedStyle(element).transform), "matrix(0, 1, -1, 0, 0, 0)");
    assert.ok(await group.getByText("Second completed tool", { exact: true }).isVisible());
    await group.screenshot({ path: resolve(evidenceRoot, "conversation-disclosure-open.png") });
    await group.locator('summary').click();
    assert.equal(await group.evaluate((element) => element.open), false);
    assert.equal(await arrow.evaluate((element) => getComputedStyle(element).transform), closedTransform);
    await page.screenshot({ path: resolve(evidenceRoot, "conversation-item-timeline-desktop.png") });
    await page.setViewportSize({ width: 560, height: 800 });
    await page.screenshot({ path: resolve(evidenceRoot, "conversation-item-timeline-mobile.png") });
    assert.ok(await page.locator(".ai-conversation").evaluate((view) =>
      view.scrollWidth <= view.clientWidth + 1), "the narrow transcript must not overflow horizontally");
    console.log(
      "PASS: item timeline, insertion, history/replay ordering, live progress, desktop/mobile layout, scroll leases and assistant whitespace in a real browser.",
    );
  }
  assert.deepEqual(errors, []);
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
