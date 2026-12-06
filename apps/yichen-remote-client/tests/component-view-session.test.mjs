import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({
  entryPoints: [fileURLToPath(new URL("../frontend/src/component-view-session.ts", import.meta.url))],
  bundle: true, write: false, platform: "node", format: "esm", metafile: true,
});
const { ComponentViewSession, ComponentViewRetirements, componentRequestKey } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const selection = { scope_epoch: "owned-epoch", workspace_id: "owned-source", source_revision: "owned-revision" };
const request = { component_id: "yichen.owned", component_version: "0.1.0", view_id: "owned.view", viewport_style_id: null };
const layout = { x: 20, y: 80, width: 640, height: 480, visible: true };
const descriptor = (portId = "original-port") => ({
  port_id: portId, instance_id: "original-instance",
  binding: { component_id: request.component_id, component_version: request.component_version,
    instance_id: "original-instance", view_id: request.view_id, viewport_style_id: "owned.style" },
});
const deferred = () => {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};

test("canonical local seed is captured and each explicit media call has a distinct display identity", async () => {
  const seed = { call_id: "original-media-call", directory_ref: "a".repeat(64), cursor: "b".repeat(64),
    entry_ref: "c".repeat(64), expected_revision: "original-revision", kind: "audio" };
  const original = { ...request, canonical_file_media_seed: seed };
  const key = componentRequestKey(original);
  assert.notEqual(key, componentRequestKey({ ...original, canonical_file_media_seed: { ...seed, call_id: "new-explicit-call" } }));
  assert.notEqual(key, componentRequestKey(request));
  const received = [];
  const session = new ComponentViewSession({
    open: async (_selection, value) => { received.push(value); return descriptor(); },
    layout: async () => {}, detach: async () => {},
  }, selection, original, assert.fail);
  seed.cursor = null;
  seed.call_id = "mutated-after-capture";
  await session.open(layout);
  assert.equal(received[0].canonical_file_media_seed.call_id, "original-media-call");
  assert.equal(received[0].canonical_file_media_seed.cursor, "b".repeat(64));
  assert.equal(Object.isFrozen(received[0].canonical_file_media_seed), true);
  assert.deepEqual(Object.keys(received[0].canonical_file_media_seed).sort(),
    ["call_id", "cursor", "directory_ref", "entry_ref", "expected_revision", "kind"]);
  session.close();
});

test("trusted display controller captures source and opens once without repeating unchanged layout", async () => {
  assert.equal(Object.keys(built.metafile.inputs).length, 1);
  const source = { ...selection };
  const original = { ...request };
  const calls = [];
  const session = new ComponentViewSession({
    open: async (...args) => { calls.push(["open", ...args]); return descriptor(); },
    layout: async (...args) => { calls.push(["layout", ...args]); },
    detach: async (...args) => { calls.push(["detach", ...args]); },
  }, source, original, assert.fail);
  source.workspace_id = "different-source";
  original.component_id = "different-component";
  await session.open(layout);
  session.setLayout({ ...layout });
  await session.open(layout);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], ["open", selection, request, layout]);
  session.close();
  await Promise.resolve();
  assert.deepEqual(calls[1], ["detach", "original-port"]);
});

test("closed display detaches its own late native port and never attaches it to a replacement", async () => {
  const opening = deferred();
  const detached = [];
  const session = new ComponentViewSession({
    open: () => opening.promise,
    layout: async () => assert.fail("a closed display cannot lay out a late result"),
    detach: async id => { detached.push(id); },
  }, selection, request, assert.fail);
  const pending = session.open(layout);
  session.close();
  opening.resolve(descriptor("late-original-port"));
  await pending;
  assert.equal(session.snapshot().phase, "closed");
  assert.deepEqual(detached, ["late-original-port"]);
});

test("hide and show retain the same port and coalesce one in-flight layout to its newest value", async () => {
  const firstLayout = deferred();
  const layouts = [];
  let creates = 0;
  const session = new ComponentViewSession({
    open: async () => { creates += 1; return descriptor(); },
    layout: async (id, value) => {
      layouts.push([id, value]);
      if (layouts.length === 1) await firstLayout.promise;
    },
    detach: async () => {},
  }, selection, request, assert.fail);
  await session.open(layout);
  session.setLayout({ ...layout, visible: false });
  session.setLayout({ ...layout, width: 700, visible: true });
  session.setLayout({ ...layout, width: 710, visible: true });
  assert.equal(layouts.length, 1);
  firstLayout.resolve();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(creates, 1);
  assert.deepEqual(layouts, [["original-port", { ...layout, visible: false }],
    ["original-port", { ...layout, width: 710, visible: true }]]);
  session.close();
});

test("unknown admission or a foreign returned binding never permits another create in the same display", async () => {
  for (const mode of ["unknown", "foreign"]) {
    let creates = 0;
    const detached = [];
    const session = new ComponentViewSession({
      open: async () => {
        creates += 1;
        if (mode === "unknown") throw "remote.mutation_outcome_unknown";
        const result = descriptor();
        result.binding.component_id = "yichen.foreign";
        return result;
      },
      layout: async () => assert.fail("unproven open must not produce a live display"),
      detach: async id => { detached.push(id); },
    }, selection, request, assert.fail);
    await session.open(layout);
    assert.equal(session.snapshot().phase, "unknown");
    await session.open(layout);
    assert.equal(creates, 1);
    assert.deepEqual(detached, mode === "foreign" ? ["original-port"] : []);
    session.close();
  }
});

test("busy display destruction keeps the original handle until its own native retry completes", async () => {
  const retirements = new ComponentViewRetirements();
  const received = [];
  const session = new ComponentViewSession({
    open: async () => descriptor(), layout: async () => {},
    detach: async id => { received.push(id); throw "remote.control_busy"; },
  }, selection, request, (id, error) => {
    assert.equal(error, "remote.control_busy");
    retirements.retain(id);
  });
  await session.open(layout);
  session.close();
  await Promise.resolve();
  assert.equal(retirements.count(), 1);
  const terminal = deferred();
  const pending = retirements.retry(async id => { received.push(id); await terminal.promise; }, assert.fail);
  await retirements.retry(() => assert.fail("single in-flight retirement retry"), assert.fail);
  assert.equal(retirements.count(), 1);
  terminal.resolve();
  await pending;
  assert.equal(retirements.count(), 0);
  assert.deepEqual(received, ["original-port", "original-port"]);
});
