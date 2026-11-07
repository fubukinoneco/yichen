import assert from "node:assert/strict";
import test from "node:test";
import type { WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";
import { createPersonalWorldRuntime } from "../src/platform/personal-pixel-room-world-runtime.js";
import { splitWorldBytes } from "../src/platform/server-pixel-room-world-runtime.js";
import { createDefaultWorld, type World } from "../src/modules/pixel-room/world-model.js";

const owner = "a".repeat(64), workspace = "b".repeat(32);
const signal = () => new AbortController().signal;

test("draft base binds actual source revision and publication reads merged owner result before clearing the original intent", async () => {
  let published: World = { ...createDefaultWorld(owner), revision: 7 };
  let draft: World | null = null;
  let failReadback = false, publicationEffects = 0;
  const parts: string[] = [], writes: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const receipts = new Map<string, Record<string, unknown>>();
  const runtime = createPersonalWorldRuntime(workspace, {
    mode: "personal",
    invokeCommand: async <TRequest, TResponse>(_tauri: string, _protocol: string, raw: TRequest): Promise<TResponse> => {
      const request = raw as WorkspaceRemoteCapabilityInvokeRequest;
      let data: Record<string, unknown>;
      if (request.action === "pixel_room.source") data = { source_owner_id: owner, source_owner_display_name: "Synthetic owner", workspace_id: workspace, has_world: true };
      else if (request.action === "pixel_room.world_read") {
        if (failReadback && request.arguments.channel === "published") {
          failReadback = false;
          throw new Error("readback link failed after real receipt");
        }
        const selected = request.arguments.channel === "draft" && draft !== null ? draft : published;
        data = worldRange(request, selected, request.arguments.channel === "draft" && draft === null);
      } else {
        assert.equal(request.action, "pixel_room.world_write_part");
        writes.push(request);
        const key = request.idempotency_key!;
        const replay = receipts.get(key);
        if (replay) data = replay;
        else {
          const index = Number(request.arguments.part_index);
          if (index === 0) parts.length = 0;
          parts[index] = String(request.arguments.fragment);
          const committed = index + 1 === request.arguments.part_count;
          let revision = Number(request.arguments.expected_revision);
          if (request.arguments.mode === "draft") assert.equal(request.arguments.expected_source_revision, 7);
          if (committed) {
            const candidate = JSON.parse(parts.join("")) as World;
            if (request.arguments.mode === "draft") draft = { ...candidate, revision: ++revision };
            else {
              publicationEffects += 1;
              published = { ...candidate, revision: ++revision, maps: candidate.maps.map((map, index) => index === 1
                ? { ...map, name: "Preserved remote public edit" } : map) };
              failReadback = true;
            }
          }
          data = { progress: { upload_id: request.arguments.upload_id, received_parts: index + 1, committed, changed: committed, revision } };
          receipts.set(key, data);
        }
      }
      return { content_id: request.content_id, action: request.action, data } as TResponse;
    },
  });
  const snapshot = await runtime.loadSnapshot(signal());
  assert.equal(snapshot.member.nativeCore, true);
  const logicalDraft = await runtime.persistence.loadDraft!(signal());
  assert.equal(logicalDraft.revision, 0);
  const changed = { ...logicalDraft, name: "New owner design" };
  const savedDraft = await runtime.persistence.save(changed, 0, signal());
  assert.equal(savedDraft.revision, 1);
  await assert.rejects(runtime.persistence.publish!(savedDraft, 7, signal()), /readback link failed/);
  const finalBefore = writes.at(-1)!;
  const saved = await runtime.persistence.publish!(savedDraft, 7, signal());
  assert.equal(publicationEffects, 1);
  assert.equal(writes.at(-1)!.idempotency_key, finalBefore.idempotency_key);
  assert.equal(writes.at(-1)!.arguments.upload_id, finalBefore.arguments.upload_id);
  assert.equal(saved.revision, 8);
  assert.equal(saved.maps[1]!.name, "Preserved remote public edit");
  runtime.dispose();
});

function worldRange(request: WorkspaceRemoteCapabilityInvokeRequest, world: World, draftFallback: boolean): Record<string, unknown> {
  const bytes = new TextEncoder().encode(JSON.stringify(world));
  const fragments = splitWorldBytes(bytes);
  let offset = 0;
  for (let index = 0; index < fragments.length; index++) {
    const fragment = fragments[index]!;
    const length = new TextEncoder().encode(fragment).byteLength;
    if (offset === request.arguments.byte_offset) return { range: { source_owner_id: owner, workspace_id: workspace,
      revision: draftFallback ? 0 : world.revision, source_revision: world.revision,
      source_channel: draftFallback ? "published" : request.arguments.channel, fragment,
      total_byte_length: bytes.byteLength, next_byte_offset: index + 1 === fragments.length ? null : offset + length } };
    offset += length;
  }
  throw new Error("fixture invalid byte offset");
}
