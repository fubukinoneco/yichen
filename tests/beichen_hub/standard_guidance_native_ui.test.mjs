import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../../core/beichen_hub/native_ui/standard-guidance.js", import.meta.url), "utf8");
const sequenceSource = readFileSync(new URL("../../core/beichen_hub/native_ui/sequence.js", import.meta.url), "utf8");
const context = vm.createContext({
  URLSearchParams, TextEncoder, location: { hash: "" },
  escapeHtml: (value) => String(value ?? "").replace(/[&<>"']/gu, (char) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]),
});
vm.runInContext(source + "\nglobalThis.guides = { createStandardGuidanceHttpPort, requireStandardGuidanceReading, standardGuidanceEntryMarkup, standardGuidanceErrorMessage, createStandardGuidanceCanvasController };", context);
const { guides } = context;
const ids = ["beichen.sequence.authoring_guide", "beichen.hub.operating_guide", "yichen.framework.operating_guide"];
const catalog = { contract: "yichen.standard-guidance.catalog.v1", navigation_kind: "guide_navigation", read_only: true, roots: ids.map((guide_id, index) => ({
  guide_id, guide_name: ["Sequence guide", "Beichen guide", "Yichen guide"][index], version: "2.0.0", description: "Same-source navigation",
  purposes: [{ purpose: "index", title: "Index", node_ids: ["index"] }, { purpose: "pixel_character", title: "Character", node_ids: ["pixel_common", "pixel_character", "pixel_room"] }],
})) };
const reading = { guide_id: ids[2], guide_name: "Yichen guide", version: "2.0.0", definition_hash: "a".repeat(64), requested_locator: ids[2], locator_kind: "root", requested_purpose: "pixel_character", purpose: "pixel_character", resolution: "known_purpose", included_nodes: ["pixel_common", "pixel_character", "pixel_room"], content: "Complete block\nC-P04\nC-PC06 final paragraph", complete: true, read_only: true };

test("native document port has only catalog and exact-purpose read, never run or arbitrary action", async () => {
  const calls = [];
  const port = guides.createStandardGuidanceHttpPort(async (url) => { calls.push(url); return {}; });
  assert.deepEqual(Object.keys(port), ["catalog", "read"]);
  await port.catalog();
  await port.read(ids[2], "pixel_character");
  assert.equal(calls[0], "/api/standard-guidance?operation=catalog");
  const query = new URL(calls[1], "http://local.invalid").searchParams;
  assert.equal(query.get("operation"), "read");
  assert.equal(query.get("guide_id"), ids[2]);
  assert.equal(query.get("purpose"), "pixel_character");
});

test("three root links are independent guide navigation, not execution edges or raw JSON nodes", () => {
  const html = guides.standardGuidanceEntryMarkup(catalog);
  for (const id of ids) assert.ok(html.includes(id));
  assert.equal((html.match(/class="standardGuidanceEntry"/gu) || []).length, 3);
  assert.ok(!html.includes("from_node") && !html.includes("run_protocol") && !html.includes("JSON.stringify"));
  assert.throws(() => guides.standardGuidanceEntryMarkup({ ...catalog, roots: [...catalog.roots, catalog.roots[0]] }));
});

test("whole selected block rejects truncation and oversized multibyte output without invented receipts", () => {
  assert.equal(guides.requireStandardGuidanceReading(reading, ids[2], "pixel_character").content, reading.content);
  for (const change of [{ complete: false }, { read_only: false }, { content: "" }, { requested_purpose: "other" }, { included_nodes: ["same", "same"] }, { content: "中".repeat(9000) }, { disclosure_receipt: "invented" }]) {
    assert.throws(() => guides.requireStandardGuidanceReading({ ...reading, ...change }, ids[2], "pixel_character"));
  }
  assert.match(guides.standardGuidanceErrorMessage(new Error("guidance_output_too_large")), /24 KiB/u);
});

function element() {
  const classes = new Set();
  return { isConnected: true, dataset: {}, style: {}, innerHTML: "", children: [], scrollTop: 0,
    classList: { add: (value) => classes.add(value), remove: (value) => classes.delete(value), contains: (value) => classes.has(value) },
    classes, closest: () => null, querySelectorAll: () => [], querySelector: () => ({ onclick: null }),
    replaceChildren(...children) { this.children = children; }, insertBefore(child) { this.children.push(child); }, setAttribute() {},
  };
}
context.document = { createElement: () => element() };

test("canvas uses selected-purpose text, retains smaller-purpose navigation on budget failure, and retires stale reads", async () => {
  const canvas = element(), documentHost = element(), viewport = element();
  const selections = [];
  const port = { catalog: async () => catalog, read: async (id, purpose) => { selections.push([id, purpose]); return reading; } };
  const controller = guides.createStandardGuidanceCanvasController({ canvas, documentHost, viewport, port });
  await controller.show(ids[2], "pixel_character");
  assert.deepEqual(selections, [[ids[2], "pixel_character"]]);
  assert.equal(documentHost.children.at(-1).textContent, reading.content);
  assert.equal(canvas.dataset.navigationKind, "guide_navigation");
  assert.ok(canvas.innerHTML.includes(`data-guide-root="${ids[2]}"`));
  const failureController = guides.createStandardGuidanceCanvasController({ canvas, documentHost, viewport, port: { catalog: async () => catalog, read: async () => { throw new Error("guidance_output_too_large"); } } });
  await failureController.show(ids[2], "pixel_character");
  assert.ok(canvas.innerHTML.includes('name="standard-guidance-purpose"'));
  assert.match(documentHost.innerHTML, /24 KiB/u);
  let resolve;
  const pending = new Promise((done) => { resolve = done; });
  const staleController = guides.createStandardGuidanceCanvasController({ canvas, documentHost, viewport, port: { catalog: async () => catalog, read: () => pending } });
  const task = staleController.show(ids[2], "pixel_character");
  staleController.clear();
  documentHost.innerHTML = "ordinary protocol";
  resolve(reading);
  await task;
  assert.equal(documentHost.innerHTML, "ordinary protocol");
  assert.equal(canvas.dataset.navigationKind, undefined);
});

test("actual Sequence loader sends a known purpose directly to the pure reader before package or full payload", async () => {
  const calls = [];
  const isolated = vm.createContext({
    URLSearchParams,
    location: { search: `?v3=sequence-canvas&guide=${ids[2]}&purpose=pixel_character` },
    v3View: "sequence-canvas",
    sequencePackageReadyScope: () => assert.fail("guide waited on package runtime"),
    api: () => assert.fail("guide read the full sequence payload"),
    renderStandardGuidancePage: async (locator, purpose) => { calls.push([locator, purpose]); },
  });
  vm.runInContext(sequenceSource + "\nglobalThis.loadGuide = loadSequence;", isolated);
  await isolated.loadGuide();
  assert.deepEqual(calls, [[ids[2], "pixel_character"]]);
});

test("actual mixed Canvas retires a pending guide when switching back to an ordinary protocol", async () => {
  const canvas = element(), documentHost = element(), viewport = element(), layout = element();
  viewport.closest = () => layout;
  viewport.setPointerCapture = () => assert.fail("guide navigation started protocol panning");
  const elements = new Map([
    ["sequenceCanvas", canvas], ["sequenceDocument", documentHost], ["sequenceViewport", viewport],
    ...["sequenceProtocolSelect", "sequenceZoomOut", "sequenceZoomReset", "sequenceZoomIn"].map((id) => [id, element()]),
  ]);
  let resolve;
  const pending = new Promise((done) => { resolve = done; });
  const isolated = vm.createContext({
    URLSearchParams, TextEncoder, location: { hash: "" },
    escapeHtml: context.escapeHtml,
    app: element(), byId: (id) => elements.get(id),
    document: { createElement: () => element() },
    refreshToolbarMarkup: () => "",
    createRefreshController: () => ({ bind() {} }), mountV3PageFrame() {},
    api: async (url) => new URL(url, "http://local.invalid").searchParams.get("operation") === "catalog" ? catalog : pending,
  });
  vm.runInContext(source + "\n" + sequenceSource + "\nglobalThis.renderMixedCanvas = renderSequenceCanvas;", isolated);
  isolated.renderMixedCanvas({
    protocols: [
      { protocol_id: ids[2], protocol_name: "Yichen guide", nodes: [], bindings: [], standard_guidance: true },
      { protocol_id: "user.ordinary", protocol_name: "Ordinary", nodes: [{ node_id: "entry", title: "Entry" }], bindings: [] },
    ],
    protocol_docs: { "user.ordinary": { title: "Ordinary", content: "Original complete document" } },
  });
  assert.equal(canvas.dataset.navigationKind, "guide_navigation");
  assert.equal(elements.get("sequenceZoomIn").disabled, true);
  viewport.onpointerdown({ target: { closest: () => null } });
  elements.get("sequenceProtocolSelect").onchange({ target: { value: "user.ordinary" } });
  assert.equal(canvas.dataset.navigationKind, undefined);
  assert.equal(elements.get("sequenceZoomIn").disabled, false);
  assert.match(canvas.innerHTML, /sequenceReadNode/u);
  assert.match(documentHost.innerHTML, /Original complete document/u);
  resolve({ ...reading, requested_purpose: null, purpose: "index", resolution: "index" });
  await pending;
  await new Promise(setImmediate);
  assert.match(documentHost.innerHTML, /Original complete document/u);
  assert.equal(canvas.dataset.navigationKind, undefined);
});
