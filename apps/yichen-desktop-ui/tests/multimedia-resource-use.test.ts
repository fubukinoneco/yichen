import assert from "node:assert/strict";
import test from "node:test";
import type { ResourceUseModuleOpenTicket, ResourceUseSnapshot, ResourceUseModuleMediaOpenResult } from "../../../.tmp/yichen-contracts/index.js";
import { createMultimediaResourcePort, mediaResourceRef, mediaResourceTarget } from "../src/platform/multimedia-resource-use.js";
import type { ResourceUseRuntimePort } from "../src/platform/resource-use.js";

const target = { kind: "local", resource_id: 12, item_id: "track-1" } as const;
const ref = mediaResourceRef(target);
const ticket: ResourceUseModuleOpenTicket = {
  use_id: "use-1", ticket_id: "ticket-1", source_id: "source-1", module_id: "system.multimedia",
  instance_policy: "existing", requested_instance_id: "media-1",
  source: { kind: "media", media_kind: "audio", display_name: "Track.wav", mime_type: "audio/wav", queue: [{ target, title: "Track.wav" }] },
};
const opened: ResourceUseModuleMediaOpenResult = {
  source: { source_id: "lease-1", url: "yichen-media://localhost/lease-1", content_fingerprint: null,
    display_name: "Track.wav", mime_type: "audio/wav", size_bytes: 64, expires_at_unix_ms: 1000 },
  lyrics_lrc: null, lyrics_tlrc: null, danmaku_cid: null,
};
function snapshot(phase: ResourceUseSnapshot["phase"]): ResourceUseSnapshot {
  return { contract_version: 1, use_id: "use-1", target, pipeline_id: "resource.local.music/v1", route: "module",
    capabilities: ["open", "play"], phase, component_id: null, tool_id: null, instance_id: null,
    created_instance: false, browser_instance_id: null, component_command_id: null, module_id: "system.multimedia",
    module_open_ticket: phase === "opening" ? ticket : null, module_open_result: null, error_code: null,
    created_at_unix_ms: 1, updated_at_unix_ms: 2 };
}
function fixture() {
  const calls: string[] = [];
  let current = true;
  let releaseFailure = false;
  let receiptFailure = false;
  const use: ResourceUseRuntimePort = {
    async prepare(request, _key, policy, instanceId) {
      assert.deepEqual(request, target);
      assert.equal(policy, "existing"); assert.equal(instanceId, "media-1");
      calls.push("prepare"); return snapshot("prepared");
    },
    async commit() { calls.push("commit"); return snapshot("opening"); },
    async cancel() { calls.push("cancel"); return { cancelled: true, snapshot: snapshot("cancelled") }; },
    async reportModuleOpen(_useId, _ticketId, result) {
      calls.push("accept"); assert.equal(result.status, "opened");
      if (receiptFailure) throw new Error("receipt unavailable");
      return { ...snapshot("completed"), module_open_ticket: ticket, module_open_result: result };
    },
  };
  const media = {
    async open(request: { expected_person_id: string; expected_workspace_id: string; instance_id: string }) {
      assert.equal(request.expected_person_id, "person-1"); assert.equal(request.expected_workspace_id, "workspace-1");
      assert.equal(request.instance_id, "media-1"); calls.push("open"); return opened;
    },
    async release(request: { module_id: string; workspace_id: string; instance_id: string; source_id: string }) {
      calls.push("release");
      assert.deepEqual(request, { module_id: "system.multimedia", workspace_id: "workspace-1", instance_id: "media-1", source_id: "lease-1" });
      if (releaseFailure) { releaseFailure = false; throw new Error("release unavailable"); }
      return { source_id: request.source_id, released: true };
    },
  };
  const adapter = createMultimediaResourcePort({ personId: "person-1", workspaceId: "workspace-1", isCurrent: () => current, use, media });
  return { adapter, calls, use, media, expire: () => { current = false; },
    failRelease: () => { releaseFailure = true; }, failReceipt: () => { receiptFailure = true; } };
}

test("module source is not acknowledged before the player accepts it", async () => {
  const f = fixture();
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available");
  if (result.status !== "available") return;
  assert.deepEqual(f.calls, ["prepare", "commit", "open"]);
  await result.accept?.(); await result.accept?.();
  await result.release?.(); await result.release?.();
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "accept", "release"]);
});

test("decode failure releases its source and cancels the unaccepted use", async () => {
  const f = fixture();
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available");
  if (result.status !== "available") return;
  await result.release?.(); await result.release?.();
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "release", "cancel"]);
});

test("release failure retains cleanup for a retry, rather than dropping the owner", async () => {
  const f = fixture(); f.failRelease();
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available");
  if (result.status !== "available") return;
  await assert.rejects(async () => result.release?.(), /release unavailable/u);
  await result.release?.();
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "release", "release", "cancel"]);
});

test("stale owners cannot acknowledge or prepare another source", async () => {
  const f = fixture();
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available");
  if (result.status !== "available") return;
  f.expire();
  await assert.rejects(async () => result.accept?.(), /owner_changed/u);
  await result.release?.();
  await assert.rejects(f.adapter.port.resolve(ref, new AbortController().signal, "media-1"), /owner_changed/u);
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "release", "cancel"]);
});

test("legacy prepared tickets still confirm the same native receipt instead of fabricating acceptance", async () => {
  const f = fixture();
  const entry = f.adapter.accept(ticket, "media-1", ref);
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available"); assert.equal(entry.opened, opened);
  if (result.status !== "available") return;
  await result.accept?.();
  assert.deepEqual(f.calls, ["open", "accept"]);
  f.adapter.forget("media-1", ref, entry);
  await result.release?.();
  assert.deepEqual(f.calls, ["open", "accept", "release"]);
});

test("unknown acknowledgement keeps cleanup responsibility without rewriting the use as cancelled", async () => {
  const f = fixture(); f.failReceipt();
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available");
  if (result.status !== "available") return;
  await assert.rejects(async () => result.accept?.(), /acceptance_unknown/u);
  await result.release?.();
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "accept", "release"]);
});

test("production resource references cannot become preview URLs or arbitrary numeric aliases", () => {
  assert.deepEqual(mediaResourceTarget(ref), target);
  assert.throws(() => mediaResourceTarget({ kind: "preview", id: "https://example.invalid/a" }), /preview_not_available/u);
  assert.throws(() => mediaResourceTarget({ kind: "external", providerId: "demo", resourceId: "012" }), /reference_invalid/u);
  const f = fixture();
  assert.throws(() => f.adapter.accept(ticket, "media-1", { kind: "local", resourceId: "99", itemId: "x" }), /ticket_mismatch/u);
  assert.deepEqual(f.calls, []);
});

test("superseding an in-flight acceptance releases its source without cancelling an uncertain native result", async () => {
  const f = fixture();
  let reject!: (reason: unknown) => void;
  f.use.reportModuleOpen = async () => { f.calls.push("accept-pending"); await new Promise<void>((_, no) => { reject = no; }); return snapshot("completed"); };
  const result = await f.adapter.port.resolve(ref, new AbortController().signal, "media-1");
  assert.equal(result.status, "available"); if (result.status !== "available") return;
  const accepting = result.accept?.();
  await result.release?.(); reject(new Error("lost_ack"));
  await assert.rejects(async () => accepting, /acceptance_unknown/);
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "accept-pending", "release"]);
});

test("a late source whose release fails stays owned by the resource adapter until flush retries it", async () => {
  const f = fixture();
  f.failRelease();
  const open = f.media.open;
  f.media.open = async request => { const result = await open(request); f.expire(); return result; };
  await assert.rejects(f.adapter.port.resolve(ref, new AbortController().signal, "media-1"), /owner_changed/);
  await f.adapter.port.flush();
  assert.deepEqual(f.calls, ["prepare", "commit", "open", "release", "release", "cancel"]);
});
