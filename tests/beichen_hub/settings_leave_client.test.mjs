import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const { outputFiles: [bundle] } = await build({
  entryPoints: [fileURLToPath(new URL("../../apps/yichen-desktop-ui/src/components/settings/beichen/settings-leave-client.ts", import.meta.url))],
  bundle: true, write: false, platform: "node", format: "esm",
});
const { createBeichenSettingsLeaveClient } = await import("data:text/javascript;base64," + Buffer.from(bundle.contents).toString("base64"));
const origin = "http://127.0.0.1:41253";
const scope = { person_id: "fixture", personal_workspace_id: "workspace", identity_epoch: 1, worker_generation: 2 };

function fixture(timeout = 50) {
  const host = Object.assign(new EventTarget(), {
    crypto: { randomUUID },
    setTimeout,
    clearTimeout,
  });
  const sent = [];
  const child = { postMessage: (message, to) => sent.push({ message, to }) };
  const frame = { contentWindow: child };
  const client = createBeichenSettingsLeaveClient(host, frame, origin, scope, timeout);
  const document = { document_id: randomUUID(), view_sequence: 2 };
  const reply = ({ data = {}, source = child, from = origin, index = sent.length - 1 } = {}) => {
    const event = Object.assign(new Event("message"), {
      origin: from,
      source,
      data: { source: "yichen.beichen.settings_ui", version: 1, kind: "leave_state",
        request_id: sent[index].message.request_id, ...document, state: "dirty", ...data },
    });
    host.dispatchEvent(event);
  };
  return { client, document, frame, reply, sent };
}

test("leave response is bound to current frame, exact origin, request and document", async () => {
  const f = fixture();
  try {
    const read = f.client.read();
    assert.equal(await f.client.read(), null, "only one pending probe");
    assert.equal(f.sent.length, 1);
    assert.deepEqual(f.sent[0].message.display_scope, scope);
    assert.equal(f.sent[0].to, origin);
    f.reply({ source: {}, data: { state: "clean" } });
    f.reply({ from: "https://invalid.test", data: { state: "clean" } });
    f.reply({ data: { request_id: randomUUID(), state: "clean" } });
    f.reply();
    const dirty = await read;
    assert.deepEqual(dirty, { ...f.document, state: "dirty" });
    const recheck = f.client.read(dirty);
    assert.deepEqual(f.sent[1].message.expected, f.document);
    f.reply({ data: { document_id: randomUUID(), state: "clean" } });
    f.reply({ data: { view_sequence: 3, state: "clean" } });
    f.reply({ data: { state: "blocked" } });
    assert.deepEqual(await recheck, { ...f.document, state: "blocked" });
  } finally { f.client.dispose(); }
});

test("timeout, frame replacement, and disposal never treat silence or late replies as permission", async () => {
  const f = fixture(20);
  try {
    assert.equal(await f.client.read(), null);
    assert.equal(f.sent.length, 1, "one bounded request, no polling");
    const replaced = f.client.read();
    const originalChild = f.frame.contentWindow;
    f.frame.contentWindow = {};
    f.reply({ source: originalChild, data: { state: "clean" } });
    f.client.invalidate();
    assert.equal(await replaced, null);
    f.frame.contentWindow = originalChild;
    const next = f.client.read();
    f.reply({ index: 1, data: { state: "clean" } });
    f.client.dispose();
    assert.equal(await next, null);
    assert.equal(await f.client.read(), null);
  } finally { f.client.dispose(); }
});
