import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";
import { pixelCssTextPlugin } from "../frontend/pixel-css-plugin.mjs";

const room = fileURLToPath(new URL("../../yichen-desktop-ui/src/modules/pixel-room/", import.meta.url));
const core = await build({ stdin: { contents: 'export * from "./world-room-core.tsx";', resolveDir: room, loader: "tsx" },
  bundle: true, write: false, format: "esm", platform: "browser", jsx: "automatic", target: "es2022", metafile: true,
  loader: { ".css": "text" },
  plugins: [pixelCssTextPlugin()] });
const original = await build({ stdin: { contents: 'export * from "./use-room-session.ts"; export * from "./world-model.ts"; export * from "./world-assets.ts";', resolveDir: room, loader: "ts" },
  bundle: true, write: false, format: "esm", platform: "browser", target: "es2022", loader: { ".css": "text" } });
const { desktopRoomSessionComposition, createDefaultWorld, createWorldAssetPort, WorldAssetUnavailableError } =
  await import(`data:text/javascript;base64,${Buffer.from(original.outputFiles[0].text).toString("base64")}`);

test("the original scene/editor core cannot import Desktop native, picker, local world or live default composition", () => {
  const inputs = Object.keys(core.metafile.inputs).map((file) => file.replaceAll("\\", "/"));
  for (const excluded of ["ipc-client.ts", "system-file-picker", "room-assets.ts", "world-assets.ts", "world-storage.ts",
    "use-room-session.ts", "world-scene-view.tsx", "world-room.tsx", "conversation-live-runtime.ts", "remote-capability-runtime.ts"])
    assert.equal(inputs.some((file) => file.endsWith(excluded) || file.includes(excluded)), false, excluded);
  assert.ok(inputs.some((file) => file.endsWith("scene/scene.tsx")));
  assert.ok(inputs.some((file) => file.endsWith("scene/panels.tsx")));
  for (const command of ["framework_respond", "workspace_remote_capability_invoke", "identity_login", "standard.file_picker"])
    assert.equal(core.outputFiles[0].text.includes(command), false, command);
});

test("Desktop compatibility keeps draft/live fallback counters and captures the draft before a failed publish", () => {
  const prior = globalThis.localStorage, values = new Map(); let rejectPublication = false;
  globalThis.localStorage = { getItem: (key) => values.get(key) ?? null,
    setItem(key, value) { if (rejectPublication && key.includes(":published:")) throw new Error("synthetic-store-failure"); values.set(key, value); },
    removeItem: (key) => values.delete(key), key: (index) => [...values.keys()][index] ?? null,
    get length() { return values.size; } };
  try {
    const owner = "a".repeat(64), local = desktopRoomSessionComposition.local;
    const first = local.load(owner, "published"), draft = structuredClone(first);
    assert.equal(first.ownerId, owner); assert.equal(first.revision, 0);
    assert.equal(local.publishedRevision(owner), 0);
    draft.maps[0].name = "Synthetic draft";
    const saved = local.save(owner, draft, { editing: true, publish: false, revision: 0, publishedRevision: 0 }, () => {});
    assert.equal(saved.world.revision, 1); assert.equal(saved.publishedRevision, 0);
    const events = [];
    const published = local.save(owner, saved.world, { editing: true, publish: true, revision: 1, publishedRevision: 0 }, (value) => {
      events.push(value.revision); assert.equal(local.publishedRevision(owner), 0);
    });
    assert.deepEqual(events, [1]); assert.equal(published.publishedRevision, 1);
    const later = structuredClone(published.world); later.maps[0].name = "Synthetic later draft";
    rejectPublication = true;
    let acceptedDraft;
    assert.throws(() => local.save(owner, later, { editing: true, publish: true, revision: 1, publishedRevision: 1 },
      (value) => { acceptedDraft = value; }));
    assert.equal(acceptedDraft.revision, 2);
    assert.equal(local.load(owner, "draft").maps[0].name, later.maps[0].name);
    assert.equal(local.load(owner, "published").maps[0].name, "Synthetic draft");
    assert.equal(local.publishedRevision(owner), 1);
  } finally { if (prior === undefined) delete globalThis.localStorage; else globalThis.localStorage = prior; }
});

test("the original remote asset wrapper still refuses missing source bytes instead of opening local assets", async () => {
  const port = createWorldAssetPort("a".repeat(64), { mode: "server" });
  await assert.rejects(port.open("synthetic-asset"), (error) => error instanceof WorldAssetUnavailableError);
  assert.equal(port.snapshot().activeRequests, 0); port.dispose();
});
