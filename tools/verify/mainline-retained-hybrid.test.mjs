import assert from "node:assert/strict";
import test from "node:test";
import { inspectCurrentRetainedGuest, validateRetainedHybridClientMode, U104_GUEST_SOURCE } from "./mainline-existing-host-two-client.mjs";

test("only the exact retained Hybrid client without its own server is admitted, not another source or a widened server role", async () => {
  const retained = await inspectCurrentRetainedGuest(), process = { pid: 30412, executable: retained.original_process.executable };
  const mode = { mode: "hybrid", revision: 1, capability_policy: { workspace_client: true, personal_workspace: true, personal_beichen: true } };
  const own = { initialized: false, server_id: null, workspace_id: null, listener: { enabled: false, state: "stopped" } };
  assert.equal(validateRetainedHybridClientMode(mode, own, retained, process, U104_GUEST_SOURCE.data).configuration_modified, false);
  for (const change of [
    (m, o, r, p) => { p.pid++; }, (m, o, r, p) => { r.source_report_path += ".other"; },
    (m, o, r, p) => { r.identity.device_id = "0".repeat(32); }, (m, o, r, p) => { o.initialized = true; },
    (m, o, r, p) => { o.listener.enabled = true; }, (m, o, r, p) => { o.listener.state = "listening"; },
    (m, o, r, p) => { m.capability_policy.workspace_client = false; }, (m, o, r, p) => { m.revision = 2; },
  ]) { const m = structuredClone(mode), o = structuredClone(own), r = structuredClone(retained), p = structuredClone(process); change(m, o, r, p);
    assert.throws(() => validateRetainedHybridClientMode(m, o, r, p, U104_GUEST_SOURCE.data)); }
});
