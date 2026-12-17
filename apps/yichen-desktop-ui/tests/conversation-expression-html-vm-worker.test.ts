import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import test, { type TestContext } from "node:test";
import type { HtmlOutput } from "../src/ai/expression/html-protocol.js";
import { attachHtmlVmWorker } from "../src/ai/expression/html-vm-worker.js";

// This fixture implements only the guest wire contract; all model scripts run in the real WASM.
const guest = `
  (() => {
    let items = [];
    let text = "";
    globalThis.draw = (value) => { text = String(value); };
    globalThis.__yichenHtmlVm = {
      start(input) { items = JSON.parse(JSON.parse(input).html); return ""; },
      nextScript() { return items.length ? JSON.stringify(items.shift()) : ""; },
      finish() { globalThis.onReady?.(); return ""; },
      event(input) { globalThis.onInput?.(JSON.parse(input)); return ""; },
      tick(input) { globalThis.onTick?.(JSON.parse(input)); return ""; },
      snapshot() {
        if (globalThis.rawSnapshot) return globalThis.rawSnapshot();
        return JSON.stringify({root:{id:1,tag:"body",attrs:{},children:[text]},styles:[]});
      }
    };
  })()
`;

type FrameMessage = Extract<HtmlOutput, { type: "frame" }>;
type ErrorMessage = Extract<HtmlOutput, { type: "error" }>;

function harness(context: TestContext, source = guest) {
  let closed = false;
  const messages: { value: HtmlOutput; time: number }[] = [];
  const emitter = new EventEmitter();
  const port = {
    onmessage: null as ((event: MessageEvent<unknown>) => void) | null,
    postMessage(value: HtmlOutput) {
      messages.push({ value, time: performance.now() });
      emitter.emit("output", value);
    },
    close() {
      closed = true;
    },
  };
  attachHtmlVmWorker(port, source);

  const send = (data: unknown) =>
    port.onmessage?.(new MessageEvent("message", { data }));
  context.after(() => send({ type: "stop" }));

  function waitFor<T extends HtmlOutput>(
    predicate: (value: HtmlOutput) => value is T,
  ): Promise<T> {
    const already = messages.map((entry) => entry.value).find(predicate);
    if (already !== undefined) return Promise.resolve(already);
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        emitter.off("output", listener);
        reject(
          new Error(
            `VM did not emit the expected output (${JSON.stringify(messages)})`,
          ),
        );
      }, 3_000);
      function listener(message: HtmlOutput): void {
        if (!predicate(message)) return;
        clearTimeout(timeout);
        emitter.off("output", listener);
        resolve(message);
      }
      emitter.on("output", listener);
    });
  }

  return {
    send,
    start(...scripts: (string | { source: string; module: boolean })[]) {
      send({
        type: "start",
        html: JSON.stringify(
          scripts.map((script) =>
            typeof script === "string"
              ? { source: script, module: false }
              : script,
          ),
        ),
      });
    },
    frame(expected: string) {
      return waitFor(
        (value): value is FrameMessage =>
          value.type === "frame" &&
          typeof value.frame.root !== "string" &&
          value.frame.root.children[0] === expected,
      );
    },
    error() {
      return waitFor((value): value is ErrorMessage => value.type === "error");
    },
    heartbeat() {
      return waitFor(
        (value): value is Extract<HtmlOutput, { type: "heartbeat" }> =>
          value.type === "heartbeat",
      );
    },
    messages,
    get closed() {
      return closed;
    },
  };
}

test("runs distinct classics and inline modules with guest microtasks but no host globals or import loader", async (context) => {
  const run = harness(context);
  run.start(
    "let counter = 6;",
    "counter *= 7; Promise.resolve().then(() => { counter += 1; });",
    {
      module: true,
      source: `
        export const marker = [
          typeof fetch, typeof XMLHttpRequest, typeof WebSocket, typeof Worker,
          typeof postMessage, typeof self, typeof window, typeof __TAURI__,
          typeof process, typeof require, typeof SharedArrayBuffer, typeof __yichenHtmlVm,
          Function("return typeof document")()
        ].every((name) => name === "undefined");
        import("https://example.invalid/no-module.js").then(
          () => draw("loaded unexpectedly"), () => draw(counter + ":" + marker + ":denied")
        );
      `,
    },
  );
  await run.frame("43:true:denied");
  assert.equal(run.closed, false);
});

test("queues bounded host events in order, coalesces consecutive pointer moves, and pumps their jobs", async (context) => {
  const run = harness(context);
  run.start(`
    const history = [];
    draw("ready");
    globalThis.onInput = (event) => Promise.resolve().then(() => {
      history.push([event.type, event.x ?? event.value, "unexpected" in event].join(":"));
      draw(history.join("|"));
    });
  `);
  await run.frame("ready");
  run.send({
    type: "event",
    event: { id: 1, type: "pointerdown", x: 1, buttons: 1 },
  });
  run.send({
    type: "event",
    event: { id: 1, type: "pointermove", x: 2, buttons: 1 },
  });
  run.send({
    type: "event",
    event: { id: 1, type: "pointermove", x: 3, buttons: 1 },
  });
  run.send({
    type: "event",
    event: { id: 1, type: "input", value: "local", unexpected: "not relayed" },
  });
  await run.frame("pointerdown:1:false|pointermove:3:false|input:local:false");

  for (let index = 0; index < 65; index += 1) {
    run.send({ type: "event", event: { id: 1, type: "click" } });
  }
  assert.equal((await run.error()).code, "execution-limit");
  assert.equal(run.closed, true);
});

test("advances guest ticks but rate-limits frame traffic, deduplicates unchanged frames and keeps idle heartbeats", async (context) => {
  const run = harness(context);
  run.start(`
    let ticks = 0;
    draw("initial");
    globalThis.onTick = (input) => {
      if (typeof input.now === "number" && ticks < 5) draw("tick " + ++ticks);
    };
  `);
  await run.frame("tick 5");
  await run.heartbeat();
  const frames = run.messages.filter((entry) => entry.value.type === "frame");
  assert.equal(frames.length, 6);
  for (const [index, frame] of frames.entries()) {
    const previous = frames[index - 1];
    if (previous) assert.ok(frame.time - previous.time >= 33);
  }
  run.send({ type: "stop" });
  assert.equal(run.closed, true);
});

test("halts both a synchronous loop and an endlessly refilled QuickJS job queue", async (context) => {
  for (const script of [
    "while (true) {}",
    "function again() { Promise.resolve().then(again); } again();",
  ]) {
    const run = harness(context);
    run.start(script);
    assert.deepEqual(await run.error(), {
      type: "error",
      code: "execution-limit",
    });
    assert.equal(run.closed, true);
    assert.equal(run.messages.length, 1);
  }
});

test("rejects resource exhaustion and thrown objects without exposing their text or inspecting guest properties", async (context) => {
  for (const script of [
    "new Uint8Array(32 * 1024 * 1024);",
    "function recurse() { return 1 + recurse(); } recurse();",
    'throw { secret: "guest-only", get name() { while (true) {} } };',
  ]) {
    const run = harness(context);
    run.start(script);
    assert.deepEqual(await run.error(), {
      type: "error",
      code: "runtime-error",
    });
    assert.equal(run.closed, true);
    assert.equal(run.messages.length, 1);
  }
});

test("rejects oversized UTF-8 input and output, malformed frames, and missing bundle code", async (context) => {
  const invalidInput = harness(context);
  invalidInput.send({ type: "start", html: "\u4e2d".repeat(50_000) });
  assert.equal((await invalidInput.error()).code, "invalid-input");
  assert.equal(invalidInput.closed, true);

  for (const script of [
    'draw("\\u4e2d".repeat(100_000));',
    'draw("a".repeat(300_000));',
  ]) {
    const frameTooLarge = harness(context);
    frameTooLarge.start(script);
    assert.equal((await frameTooLarge.error()).code, "frame-limit");
    assert.equal(frameTooLarge.closed, true);
  }

  const malformed = harness(context);
  malformed.start(
    'globalThis.rawSnapshot = () => JSON.stringify({root:{id:1,tag:"body",attrs:{},children:[{}]},styles:[]});',
  );
  assert.equal((await malformed.error()).code, "runtime-error");
  assert.equal(malformed.closed, true);

  const missingBundle = harness(context, "");
  missingBundle.start();
  assert.equal((await missingBundle.error()).code, "engine-unavailable");
  assert.equal(missingBundle.closed, true);
});
