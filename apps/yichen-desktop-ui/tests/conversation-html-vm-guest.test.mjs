import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";
import variant from "@jitl/quickjs-singlefile-cjs-release-sync";
import { newQuickJSWASMModuleFromVariant } from "quickjs-emscripten-core";

const source = (await build({
  entryPoints: [fileURLToPath(new URL("../src/ai/expression/html-vm-guest.js", import.meta.url))],
  bundle: true,
  format: "iife",
  platform: "browser",
  target: "es2022",
  minify: true,
  write: false,
})).outputFiles[0].text;
const wasm = await newQuickJSWASMModuleFromVariant(variant.default ?? variant);

function guest(t, html) {
  const runtime = wasm.newRuntime({ memoryLimitBytes: 16 * 1024 * 1024, maxStackSizeBytes: 256 * 1024 });
  const vm = runtime.newContext();
  const unwrap = (result) => {
    if (result.value) return result.value;
    const error = vm.dump(result.error);
    result.dispose();
    assert.fail(JSON.stringify(error));
  };
  const execute = (script, module = false) => {
    unwrap(vm.evalCode(script, "fixture-inline.js", { type: module ? "module" : "global" })).dispose();
  };
  execute(source);
  const bridge = unwrap(vm.evalCode("(() => { const api = __yichenHtmlVm; delete globalThis.__yichenHtmlVm; return api; })()"));
  t.after(() => { bridge.dispose(); vm.dispose(); runtime.dispose(); });
  function call(name, data) {
    const method = vm.getProp(bridge, name);
    const arg = vm.newString(data === undefined ? "" : JSON.stringify(data));
    try {
      const result = unwrap(vm.callFunction(method, vm.undefined, arg));
      try { assert.equal(vm.typeof(result), "string"); return vm.getString(result); }
      finally { result.dispose(); }
    } finally { arg.dispose(); method.dispose(); }
  }
  function jobs() {
    const result = runtime.executePendingJobs(64);
    try { assert.equal(result.error, undefined); assert.equal(runtime.hasPendingJob(), false); }
    finally { result.dispose(); }
  }
  call("start", { html });
  for (let raw = call("nextScript"); raw; raw = call("nextScript")) {
    const script = JSON.parse(raw);
    execute(script.source, script.module);
    jobs();
  }
  call("finish");
  jobs();
  let lastFrame;
  return {
    call,
    frame() {
      const packet = call("snapshot");
      if (packet === "!") throw new RangeError("HTML guest budget exceeded");
      if (packet) lastFrame = JSON.parse(packet);
      return lastFrame;
    },
    event: (id, type, other) => { call("event", { id, type, ...other }); jobs(); },
    tick: (now) => { call("tick", { now }); jobs(); },
  };
}

function element(node, id) {
  if (typeof node === "string") return undefined;
  if (node.attrs.id === id) return node;
  for (const child of node.children) {
    const match = element(child, id);
    if (match) return match;
  }
}

test("guest normalizes fragments, evaluates ordered classic and module scripts, and publishes only a data tree", (t) => {
  const app = guest(t, `<style>p { color: teal }</style><p id="status">waiting</p><span id="entities">&amp;&#65;</span>
    <script type="application/json" id="data">{"ok":true}</script>
    <script src="https://example.invalid/never.js">throw new Error("must not run");</script>
    <script type="module">
      export const suffix = "module";
      result.push(suffix, document.currentScript === null && document.readyState === "interactive");
    </script>
    <script id="firstScript">
      const result = [document.currentScript.id, JSON.parse(data.textContent).ok];
    </script>
    <script>
      result.push(window === globalThis && self === window && document.defaultView === window && top === window);
      result.push([typeof fetch, typeof XMLHttpRequest, typeof Worker, typeof process, typeof localStorage,
        typeof __TAURI_INTERNALS__, typeof __yichenHtmlVm].every((kind) => kind === "undefined"));
      result.push(btoa(atob("YWJj")) === "YWJj" && entities.textContent === "&A");
      document.addEventListener("DOMContentLoaded", () => result.push(document.readyState));
      window.onload = () => Promise.resolve().then(() => {
        document.getElementById("status").textContent = result.concat(document.readyState).join("/");
      });
    </script>`);
  const { root, styles } = app.frame();
  assert.equal(root.tag, "body");
  assert.deepEqual(styles, ["p { color: teal }"]);
  assert.ok(root.children.every((node) => typeof node === "string" || node.tag !== "script"));
  assert.deepEqual(element(root, "status").children, ["firstScript/true/true/true/true/module/true/interactive/complete"]);
  assert.equal(app.call("snapshot"), "", "an idle document is not serialized again");
});

test("virtual clicks, form state, focus, bubbling and a stale node id follow their own document", (t) => {
  const app = guest(t, `<!doctype html><html><head></head><body class="demo">
    <form id="form" onsubmit="event.preventDefault(); submitted.textContent =
      new FormData(this).get('name') + '/' + check.checked + '/' + choices.value;">
      <input id="field" name="name" value="original">
      <input id="check" type="checkbox" checked>
      <input id="slider" type="range" min="0" max="20">
      <select id="choices"><option>First</option><option value="2">Second</option></select>
      <button id="action" type="button" onclick="audit.textContent += event.offsetX;">Check</button>
      <button id="commit" type="submit">Submit</button>
      <button id="undo" type="reset">Reset</button>
    </form><p id="audit"></p><p id="submitted"></p><span id="ephemeral"></span>
    <script>
      const form = document.getElementById("form");
      form.addEventListener("click", (event) => { if (event.target.id === "action") audit.textContent += "C"; }, true);
      form.addEventListener("click", function (event) {
        if (event.target.id === "action" && this === form && event.currentTarget === form) audit.textContent += "B";
      });
      action.addEventListener("click", () => { audit.textContent += "1"; }, { once: true });
      field.onfocus = () => { if (document.activeElement === field) audit.textContent += "F"; };
      const removed = ephemeral;
      removed.onclick = () => { audit.textContent += "stale"; };
      action.addEventListener("click", () => removed.remove());
    </script></body></html>`);
  let { root } = app.frame();
  const ids = Object.fromEntries(["action", "field", "check", "choices", "undo", "ephemeral"]
    .map((id) => [id, element(root, id).id]));
  assert.equal(root.attrs.class, "demo");
  assert.equal(element(root, "action").attrs.onclick, undefined);
  assert.equal(element(root, "choices").value, "First");
  assert.equal(element(root, "check").checked, true);
  assert.equal(element(root, "slider").value, "10");
  app.event(ids.field, "focusin");
  app.event(ids.action, "click", { x: 4 });
  app.event(ids.ephemeral, "click");
  app.event(ids.action, "click", { x: 5 });
  app.event(ids.field, "input", { value: "changed" });
  app.event(ids.check, "click", { checked: false });
  app.event(ids.choices, "change", { value: "2" });
  app.event(ids.field, "keydown", { key: "Enter" });
  ({ root } = app.frame());
  assert.deepEqual(element(root, "audit").children, ["FC41BC5B"]);
  assert.deepEqual(element(root, "submitted").children, ["changed/false/2"]);
  assert.equal(element(root, "ephemeral"), undefined);
  assert.equal(element(root, "field").id, ids.field);
  app.event(ids.undo, "click");
  ({ root } = app.frame());
  assert.equal(element(root, "field").value, "original");
  assert.equal(element(root, "check").checked, true);
  assert.equal(element(root, "choices").value, "First");
});

test("timer and animation turns are virtual; complete canvas clears compact the replay without losing state", (t) => {
  const app = guest(t, `<canvas id="draw" width="100" height="60"></canvas><output id="elapsed">before</output>
    <script>
      const ctx = draw.getContext("2d");
      const started = performance.timeOrigin;
      if (draw.getContext("webgl") !== null || ctx.canvas !== draw || draw.width !== 100) throw new Error("canvas");
      ctx.fillStyle = "red";
      let step = 0;
      let animation;
      let count = 0;
      const interval = setInterval(() => {
        if (++count === 3) { clearInterval(interval); queueMicrotask(() => elapsed.textContent = "done"); }
      }, 10);
      function render(timestamp) {
        ctx.clearRect(0, 0, 100, 60);
        ctx.fillRect(step++ % 60, 2, 4, 5);
        ctx.beginPath();
        ctx.save();
        ctx.translate(5, 4);
        ctx.arc(5, 5, 3, 0, Math.PI, false);
        ctx.restore();
        ctx.fill();
        draw.dataset.timestamp = String(timestamp);
        animation = requestAnimationFrame(render);
      }
      animation = requestAnimationFrame(render);
      draw.onclick = (event) => {
        const bounds = draw.getBoundingClientRect();
        draw.dataset.pointer = String((event.clientX - bounds.left) * draw.width / bounds.width);
        cancelAnimationFrame(animation);
      };
    </script>`);
  const start = Date.now() + 1000;
  for (let step = 0; step < 160; step += 1) app.tick(start + 34 * step);
  let { root } = app.frame();
  const canvas = element(root, "draw");
  assert.equal(canvas.attrs.width, "100");
  assert.deepEqual(element(root, "elapsed").children, ["done"]);
  assert.ok(canvas.canvas.length < 20, "long-running animation retains only replayable current state");
  assert.ok(canvas.canvas.some((item) => item[0] === "set" && item[1] === "fillStyle" && item[2] === "red"));
  assert.deepEqual(canvas.canvas.find((item) => item[0] === "fillRect"), ["fillRect", 39, 2, 4, 5]);
  assert.ok(canvas.canvas.some((item) => item[0] === "arc" && item.at(-1) === false));
  app.event(canvas.id, "click", { x: 32 });
  app.tick(start + 10_000);
  ({ root } = app.frame());
  assert.deepEqual(element(root, "draw").canvas, canvas.canvas);
  assert.equal(element(root, "draw").attrs["data-pointer"], "32");
});

test("the guest fails bounded documents, script queues and timer allocations explicitly", (t) => {
  const app = guest(t, "<main>" + "<div>".repeat(40) + "deep" + "</div>".repeat(40) + "</main>");
  assert.throws(app.frame, /HTML guest budget exceeded/);
  assert.throws(() => guest(t, "<script>0</script>".repeat(33)), /HTML guest budget exceeded/);
  assert.throws(() => guest(t, "<script>for (let i = 0; i < 257; i++) setTimeout(() => {}, 1)</script>"),
    /HTML guest budget exceeded/);
});
