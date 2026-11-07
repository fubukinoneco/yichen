import { build } from "esbuild";
import { writeFile, mkdir } from "node:fs/promises";
import { pathToFileURL, fileURLToPath } from "node:url";
import path from "node:path";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../../..");
const output = path.join(root, ".tmp", "pixel-room-template");
await mkdir(output, { recursive: true });
const bundle = path.join(output, "template.mjs");
await build({ stdin: { contents: `export {createRoomPreset} from './scene/preset.ts'; export {scenePresetWorld} from './scene-world.ts'; export {createDefaultWorld,validateWorld} from './world-model.ts';`,
  resolveDir: here }, outfile: bundle, bundle: true, platform: "node", format: "esm", logLevel: "silent" });
const { createRoomPreset, scenePresetWorld, createDefaultWorld, validateWorld } = await import(pathToFileURL(bundle).href);
const base = { ...createDefaultWorld("template-owner"), tileDefinitions: [] };
const world = scenePresetWorld(createRoomPreset("template-owner"), "template-owner", false, base);
world.revision = 0;
const validation = validateWorld(world, { forPublish: true });
if (!validation.valid) {
  console.error(JSON.stringify(validation.issues, null, 2));
  process.exitCode = 1;
} else {
  await writeFile(path.join(here, "world-template.json"), `${JSON.stringify(world, null, 2)}\n`);
  console.log(JSON.stringify({ maps: world.maps.map(map => ({ id: map.id, entry: map.entry, columns: map.columns, rows: map.rows, portals: map.portals })), furniture: world.furnitureDefinitions.length, avatars: world.avatars.length }));
}
