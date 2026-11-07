import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const MAX_LINE = 128 * 1024, MAX_REQUESTS = 128, MAX_BYTES = 8 * 1024 * 1024;
let requestId = 0, received = 0, sent = 0, complete = false, initialized = false, owner, stage = "bootstrap";
const pending = new Map();
const deadline = setTimeout(() => process.exit(2), 120_000);
let inputLineBytes = 0;
process.stdin.on("data", (chunk) => {
  for (const byte of chunk) {
    if (++inputLineBytes > MAX_LINE) process.exit(3);
    if (byte === 10) inputLineBytes = 0;
  }
});
const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
let initialize;
const context = new Promise((resolve) => { initialize = resolve; });
lines.on("line", (line) => {
  const bytes = Buffer.byteLength(line) + 1;
  received += bytes;
  if (bytes > MAX_LINE || received + sent > MAX_BYTES) { process.exit(3); }
  const value = JSON.parse(line);
  if (!initialized) { initialized = true; initialize(value); return; }
  assert.equal(typeof value.ok, "boolean");
  assert.deepEqual(Object.keys(value).sort(), value.ok ? ["data", "id", "ok"] : ["code", "id", "ok"]);
  assert.equal(value.id, requestId);
  const request = pending.get(value.id);
  assert.ok(request);
  pending.delete(value.id);
  value.ok ? request.resolve(value.data) : request.reject(value.code);
});
lines.on("close", () => {
  for (const request of pending.values()) request.reject("fixture.pixel_stdio_closed");
  pending.clear();
  if (!complete) process.exitCode = 4;
});

function rpc(action, payload) {
  assert.equal(pending.size, 0, "one bounded original broker call at a time");
  const id = ++requestId;
  assert.ok(id <= MAX_REQUESTS);
  const message = JSON.stringify({ id, action, ...(payload === undefined ? {} : { payload }) }) + "\n";
  sent += Buffer.byteLength(message);
  assert.ok(Buffer.byteLength(message) <= MAX_LINE && received + sent <= MAX_BYTES);
  const result = new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
  process.stdout.write(message);
  return result;
}

try {
  const info = await context;
  assert.deepEqual(Object.keys(info).sort(), ["member_id", "selection"]);
  const resolveDir = fileURLToPath(new URL("../../../frontend/src/", import.meta.url));
  const built = await build({ stdin: { contents: 'export * from "./pixel-view-sessions.ts";', resolveDir, loader: "ts" },
    bundle: true, write: false, format: "esm", platform: "node", target: "es2022" });
  const { SessionPixelRoomViews } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
  const selected = Object.freeze(info.selection);
  const sameSource = (selection) => assert.deepEqual(selection, selected);
  const broker = {
    pixelRoomRead(selection, read) { sameSource(selection); return rpc("read", read); },
    pixelRoomMutate(selection, mutation) {
      sameSource(selection);
      if (mutation.kind === "map_part") return rpc("map", mutation.part);
      if (mutation.kind === "abort") return rpc("abort", mutation.abort);
      throw new Error("fixture.fixed_pixel_action_only");
    },
  };
  stage = "refresh_page";
  await rpc("refresh_page");
  owner = new SessionPixelRoomViews(broker);
  owner.select([selected]);
  stage = "load_world";
  const first = await owner.open(selected, "actual-editor", AbortSignal.timeout(110_000));
  const initial = first.composition.viewState.restore();
  const ownKey = `member:${selected.workspace_id}:${info.member_id}`;
  const privateMap = initial.world.maps.find((map) => map.ownership.kind === "personal" && map.ownership.ownerId === ownKey);
  const publicMap = initial.world.maps.find((map) => map.ownership.kind === "public");
  assert.ok(privateMap && publicMap);
  const draft = structuredClone(initial.world);
  draft.maps = draft.maps.map((map) => map.id === privateMap.id ? { ...map, name: "Actual thin private design" }
    : map.id === publicMap.id ? { ...map, name: "Actual thin public design" } : map);
  const progress = [];
  stage = "save_maps";
  const committed = await first.persistence.save(draft, initial.committedWorld.revision, AbortSignal.timeout(90_000),
    (result) => progress.push([...result.savedMapIds]));
  assert.equal(committed.revision, initial.world.revision + 2);
  assert.equal(progress.length, 2);
  const expectedMaps = draft.maps.filter((map) => map.id === publicMap.id || map.id === privateMap.id).map((map) => map.id);
  assert.deepEqual(progress[0], expectedMaps.slice(0, 1));
  assert.deepEqual(progress[1], expectedMaps);
  assert.equal(first.snapshot().status, "ready");
  assert.equal(first.composition.viewState.restore().dirty, false);
  const retained = first.composition.viewState.restore();
  const localDraft = structuredClone(retained.world);
  localDraft.maps = localDraft.maps.map((map) => map.id === privateMap.id ? { ...map, name: "Retained unsubmitted view design" } : map);
  first.composition.viewState.store({ ...retained, world: localDraft, dirty: true, editing: true });
  first.detach();
  stage = "reopen_view";
  const second = await owner.open(selected, "actual-editor", AbortSignal.timeout(15_000));
  assert.equal(second.composition.viewState.restore().world.maps.find((map) => map.id === privateMap.id).name,
    "Retained unsubmitted view design");
  assert.equal(second.composition.viewState.restore().committedWorld.maps.find((map) => map.id === privateMap.id).name,
    "Actual thin private design");
  second.detach();
  owner.dispose(); owner = undefined;
  const message = JSON.stringify({ id: ++requestId, action: "done", payload: { passed: true,
    stage: "complete",
    initial_revision: initial.world.revision, final_revision: committed.revision, private_map_id: privateMap.id,
    public_map_id: publicMap.id, saved_maps: expectedMaps, draft_survived_close: true } }) + "\n";
  sent += Buffer.byteLength(message);
  assert.ok(requestId <= MAX_REQUESTS && Buffer.byteLength(message) <= MAX_LINE && sent + received <= MAX_BYTES);
  complete = true;
  process.stdout.write(message);
} catch {
  if (requestId < MAX_REQUESTS && pending.size === 0) {
    const message = JSON.stringify({ id: ++requestId, action: "done", payload: { passed: false, stage,
      initial_revision: 0, final_revision: 0, private_map_id: "", public_map_id: "", saved_maps: [], draft_survived_close: false } }) + "\n";
    if (Buffer.byteLength(message) <= MAX_LINE && sent + received + Buffer.byteLength(message) <= MAX_BYTES)
      process.stdout.write(message);
  }
  process.exitCode = 1;
} finally {
  owner?.dispose();
  clearTimeout(deadline);
  lines.close();
  process.stdin.destroy();
}
