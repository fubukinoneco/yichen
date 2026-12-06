import assert from "node:assert/strict";
import test from "node:test";
import { exportSceneCharacterImage, exportSceneCharacterPackage } from "../src/modules/pixel-room/scene/assets.js";
import { SceneAssetRuntime } from "../src/modules/pixel-room/scene/asset-runtime.js";
import { isBuiltinCharacterImage, MAX_CHARACTER_IMAGE_BYTES, parseCharacterPackage } from "../src/modules/pixel-room/scene/characters.js";

const png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=";

test("portable builtins keep the download package identity without allowing reserved imports", async () => {
  const character = { id: "builtin:campus-boy-shirt", name: "Export fixture", image: png };
  const exported = parseCharacterPackage(JSON.parse(await exportSceneCharacterPackage(character)));
  assert.equal(exported.id, "campus-boy-shirt");
  assert.equal(exported.image, png);
  await assert.rejects(exportSceneCharacterPackage({ ...character, id: "builtin:unregistered" }), /内置角色编号/u);
  const custom = parseCharacterPackage(JSON.parse(await exportSceneCharacterPackage({ ...character, id: "custom-kept" })));
  assert.equal(custom.id, "custom-kept");
});

test("character export accepts only declared builtins, scoped assets, or bounded inline PNG", async () => {
  assert.equal(await exportSceneCharacterImage(png), png);
  assert.equal(isBuiltinCharacterImage("/pixel-room/v3/characters/frames/01/movement-down-0.png"), true);
  for (const source of ["https://example.invalid/private.png", "blob:unowned", "file:///secret.png",
    "/pixel-room/v3/characters/frames/01/../secret.png", "/pixel-room/v3/characters/frames/01/not-declared.png", "asset:unbound"]) {
    await assert.rejects(exportSceneCharacterImage(source), /来源不可导出/u);
  }
  await assert.rejects(exportSceneCharacterImage(`data:image/png;base64,${"A".repeat(Math.ceil(MAX_CHARACTER_IMAGE_BYTES / 3) * 4 + 4)}`), /大小限制/u);
});

test("late scoped image cannot escape a closed view during export", async () => {
  let complete!: (value: { src: string; width: number; height: number; release(): void }) => void;
  let released = 0;
  const runtime = new SceneAssetRuntime({ scope: "owner-a", open: () => new Promise(resolve => { complete = resolve; }) });
  const pending = exportSceneCharacterImage("asset:authorized-ref", runtime);
  await Promise.resolve();
  runtime.dispose();
  complete({ src: "blob:owned", width: 1, height: 1, release: () => { released += 1; } });
  await assert.rejects(pending);
  assert.equal(released, 1);
  assert.equal(runtime.snapshot().assetLeases, 0);
});
