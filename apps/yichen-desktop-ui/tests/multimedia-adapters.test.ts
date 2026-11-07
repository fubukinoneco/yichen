import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { standardTextDraftPort } from "../src/modules/multimedia/adapters/text-tool.js";
import { createHostResourcePort } from "../src/modules/multimedia/adapters/host-resources.js";
import { createDesktopPlaylistPersistence, createDesktopPlaylistStoreBridge, durablePlaylists } from "../src/modules/multimedia/adapters/desktop-playlists.js";
import { RESERVED_MESSAGE, resourceKey, type Playlist } from "../src/modules/multimedia/contracts.js";

test("notes use real text.plain validation with isolated in-memory buffers", () => {
  const first = standardTextDraftPort.create("one");
  const second = standardTextDraftPort.create("two");
  first.replaceText("课堂记录\n原文不保存");
  assert.equal(first.getText(), "课堂记录\n原文不保存");
  assert.equal(second.getText(), "");
  assert.throws(() => first.replaceText("x".repeat(300_000)));
  assert.equal(first.getText(), "课堂记录\n原文不保存");
});

test("unconnected host resource path is reserved, not invalid and no fake authorization", async () => {
  const result = await createHostResourcePort().resolve({ kind: "local", resourceId: "r", itemId: "i" }, new AbortController().signal, "instance-1");
  assert.deepEqual(result, { status: "reserved", message: RESERVED_MESSAGE });
});

test("host outages are contained and never become a missing ID", async () => {
  const result = await createHostResourcePort({ resolveForPlayback: async () => { throw new Error("offline"); } })
    .resolve({ kind: "local", resourceId: "r", itemId: "i" }, new AbortController().signal, "instance-1");
  assert.equal(result.status, "unavailable");
});

test("production playlist persistence carries CAS and excludes ephemeral media and drafts", async () => {
  let saved: Playlist[] = [];
  const expected: number[] = [];
  const port = createDesktopPlaylistPersistence({ load: async () => ({ schema_version: 1, revision: 4, playlists: [] }),
    save: async (revision, playlists) => { expected.push(revision); saved = playlists; return { schema_version: 1, revision: revision + 1, playlists }; } });
  await assert.rejects(port.save([]), /尚未成功读取/);
  await port.load();
  await port.save([{ id: "p", name: "My list", entries: [
    { id: "e", ref: { kind: "local", resourceId: "1", itemId: "track" }, title: "Track",
      availability: "available", cover: "blob:private-preview", message: "temporary" },
    { id: "demo", ref: { kind: "preview", id: "coast" }, title: "Preview", availability: "unchecked" },
  ] }]);
  assert.deepEqual(expected, [4]);
  assert.equal(saved[0]?.entries.length, 1);
  assert.doesNotMatch(JSON.stringify(saved), /blob:|temporary|preview|"(?:note|sourceId|url|cover|message)":/);
  assert.deepEqual(durablePlaylists(saved), saved);
});

test("failed or future-version loads never authorize overwriting the existing playlist store", async () => {
  let writes = 0;
  const port = createDesktopPlaylistPersistence({
    load: async () => ({ schema_version: 99 as 1, revision: 4, playlists: [] }),
    save: async () => { writes += 1; return { schema_version: 1, revision: 5, playlists: [] }; },
  });
  await assert.rejects(port.load(), /版本不可用/);
  await assert.rejects(port.save([]), /尚未成功读取/);
  assert.equal(writes, 0);
});

test("resource identity comparison cannot collide on delimiter characters", () => {
  assert.notEqual(resourceKey({ kind: "local", resourceId: "a:b", itemId: "c" }),
    resourceKey({ kind: "local", resourceId: "a", itemId: "b:c" }));
});

test("desktop playlist bridges pin their owner even when a delayed save crosses identity activation", async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: globalThis });
  const owner = { personId: "person-1", workspaceId: "workspace-1" };
  let active = { ...owner };
  let writes = 0;
  const captured: Array<{ expected_person_id: string; expected_workspace_id: string }> = [];
  mockIPC((_command, input) => {
    const request = (input as { request: { protocol_version: object; trace: object; command_id: string;
      payload: { expected_person_id: string; expected_workspace_id: string } } }).request;
    const payload = request.payload;
    captured.push(payload);
    if (payload.expected_person_id !== active.personId || payload.expected_workspace_id !== active.workspaceId) {
      throw "multimedia.store_owner_mismatch";
    }
    if (_command === "multimedia_playlists_save") writes += 1;
    return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
      outcome: { status: "succeeded", data: { schema_version: 1, revision: writes, playlists: [] } } };
  });
  try {
    const bridge = createDesktopPlaylistStoreBridge(owner);
    const persistence = createDesktopPlaylistPersistence(bridge);
    await persistence.load();
    active = { personId: "person-2", workspaceId: "workspace-2" };
    owner.personId = active.personId;
    owner.workspaceId = active.workspaceId;
    await assert.rejects(persistence.save([]), { code: "multimedia.store_owner_mismatch" });
    await assert.rejects(bridge.load(), { code: "multimedia.store_owner_mismatch" });
    assert.equal(writes, 0);
    assert.ok(captured.every(payload => payload.expected_person_id === "person-1" && payload.expected_workspace_id === "workspace-1"));
  } finally {
    clearMocks();
    if (previous) Object.defineProperty(globalThis, "window", previous);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
