import { SceneAssetRuntime } from "../../src/modules/pixel-room/scene/asset-runtime.js";
import { exportSceneCharacterPackage, getAssetDiagnostics } from "../../src/modules/pixel-room/scene/assets.js";
import { getCharacterLibrary, parseCharacterPackage } from "../../src/modules/pixel-room/scene/characters.js";
import type { CharacterDefinition } from "../../src/modules/pixel-room/scene/types.js";

function sources(character: CharacterDefinition): string[] {
  return [character.image, ...Object.values(character.directionImages ?? {}),
    ...Object.values(character.animations ?? {}).flatMap(clip => [
      ...clip.frames, ...Object.values(clip.directions ?? {}).flat(),
    ])];
}

async function decoded(source: string): Promise<HTMLImageElement> {
  const image = new Image();
  image.src = source;
  await image.decode();
  return image;
}

async function pixels(source: string): Promise<string> {
  const image = await decoded(source);
  const canvas = document.createElement("canvas");
  canvas.width = image.naturalWidth;
  canvas.height = image.naturalHeight;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  if (!context) throw new Error("fixture.canvas_unavailable");
  context.drawImage(image, 0, 0);
  const data = context.getImageData(0, 0, canvas.width, canvas.height).data;
  const digest = await crypto.subtle.digest("SHA-256", data);
  const result = `${canvas.width}x${canvas.height}:${Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("")}`;
  canvas.width = 0;
  canvas.height = 0;
  return result;
}

async function run() {
  const results: Array<{ id: string; frames: number; uniqueFrames: number; bytes: number }> = [];
  for (const builtin of getCharacterLibrary({ characters: [] })) {
    const portableText = await exportSceneCharacterPackage(builtin);
    const portable = parseCharacterPackage(JSON.parse(portableText));
    if (portable.id !== builtin.id.slice("builtin:".length)) throw new Error("fixture.package_identity_changed");
    if (JSON.stringify(portable.contactPoints) !== JSON.stringify(builtin.contactPoints)) throw new Error("fixture.contact_points_changed");
    const before = sources(builtin);
    const after = sources(portable);
    if (before.length !== after.length) throw new Error("fixture.frames_lost");
    const checked = new Map<string, string>();
    for (let index = 0; index < before.length; index += 1) {
      const original = before[index]!;
      const exported = after[index]!;
      if (checked.has(original)) {
        if (checked.get(original) !== exported) throw new Error("fixture.duplicate_frame_changed");
        continue;
      }
      if (await pixels(original) !== await pixels(exported)) throw new Error(`fixture.pixel_difference:${builtin.id}:${index}`);
      checked.set(original, exported);
    }
    const thumbnail = await decoded(portable.image);
    thumbnail.alt = builtin.name;
    thumbnail.width = 128;
    thumbnail.height = 128;
    document.querySelector("main")!.append(thumbnail);
    results.push({ id: portable.id, frames: before.length, uniqueFrames: checked.size, bytes: new TextEncoder().encode(portableText).byteLength });
  }
  const first = getCharacterLibrary({ characters: [] })[0]!;
  const image = await decoded(first.image);
  const canvas = document.createElement("canvas");
  canvas.width = image.naturalWidth;
  canvas.height = image.naturalHeight;
  canvas.getContext("2d")!.drawImage(image, 0, 0);
  const blob = await new Promise<Blob>((resolve, reject) => canvas.toBlob(value => value ? resolve(value) : reject(new Error("fixture.png_failed")), "image/png"));
  const url = URL.createObjectURL(blob);
  let opens = 0;
  let releases = 0;
  const runtime = new SceneAssetRuntime({ scope: "export-fixture", open: async () => {
    opens += 1;
    return { src: url, width: canvas.width, height: canvas.height, release: () => { releases += 1; URL.revokeObjectURL(url); } };
  } });
  try {
    const custom = parseCharacterPackage(JSON.parse(await exportSceneCharacterPackage({
      id: "custom-owned", name: "Owned export", image: "asset:fixture-character-frame",
      animations: { idle: { frames: ["asset:fixture-character-frame"], frameMs: 1000, playback: "loop" } },
    }, runtime)));
    if (await pixels(custom.image) !== await pixels(first.image)) throw new Error("fixture.owned_pixels_changed");
    if (opens !== 1) throw new Error("fixture.repeated_owner_open");
  } finally {
    runtime.dispose();
    canvas.width = 0;
    canvas.height = 0;
  }
  if (releases !== 1 || runtime.snapshot().assetLeases !== 0 || getAssetDiagnostics().pendingImages !== 0) {
    throw new Error("fixture.export_lease_leaked");
  }
  return { builtins: results, owned: { opens, releases, pendingImages: getAssetDiagnostics().pendingImages } };
}

Object.assign(globalThis, { pixelCharacterExportHarness: { run } });
