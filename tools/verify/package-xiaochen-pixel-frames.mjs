import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

const require = createRequire(import.meta.url);
const sharp = require(process.env.YICHEN_SHARP_PACKAGE ?? "sharp");
const [actionsPath, posesPath] = process.argv.slice(2);
assert.ok(actionsPath && posesPath, "Pass the two generated source atlases");
const output = resolve("assets/ai-avatar/pixel-room/xiaochen");
await mkdir(resolve(output, "frames"), { recursive: true });
const actions = await readFile(actionsPath);
const poses = await readFile(posesPath);
const actionSize = await sharp(actions).metadata();
const poseSize = await sharp(poses).metadata();
assert.equal(actionSize.width, 1536);
assert.equal(actionSize.height, 1024);
assert.equal(poseSize.width % 4, 0);
assert.equal(poseSize.height % 3, 0);
assert.equal(poseSize.width / 4, poseSize.height / 3);
assert.ok(actionSize.hasAlpha && poseSize.hasAlpha);
const poseCell = poseSize.width / 4;
assert.equal(poseCell, 362, "The measured separators belong to the corrected 1448x1086 atlas");
// Generated artwork is not exactly cell-aligned. These cuts are in fully
// transparent gaps so complete chair legs and horizontal bed poses survive.
const poseRows = [0, 383, 739, 1086];
const poseColumns = [[0, 362, 724, 1086, 1448], [0, 362, 724, 1086, 1448], [0, 320, 780, 1030, 1448]];
const directions = ["down", "left", "up", "right"];
// These separators follow the actual generated rows, not the intended grid;
// the first standing row extends past y=256. Never clip feet at that boundary.
const actionRows = [0, 286, 532, 766, 1024];
const definitions = [
  { action: "idle", frame: 0, row: 0, column: 0 },
  { action: "walk", frame: 0, row: 0, column: 4 },
  { action: "walk", frame: 1, row: 1, column: 0 },
  { action: "sit", frame: 0, row: 0, corrected: true },
  { action: "lie", frame: 0, row: 2, corrected: true },
  { action: "work", frame: 0, row: 2, column: 4 },
  { action: "work-seated", frame: 0, row: 1, corrected: true },
  { action: "exercise", frame: 0, row: 3, column: 4 },
];
const clips = {};
const validation = [];
for (const definition of definitions) {
  const clip = clips[definition.action] ??= { frames: [], frameMs: 750, playback: "loop", directions: {} };
  for (const [index, direction] of directions.entries()) {
    const corrected = definition.corrected === true;
    const source = corrected ? poses : actions;
    const tile = corrected
      ? { left: poseColumns[definition.row][index], top: poseRows[definition.row],
          width: poseColumns[definition.row][index + 1] - poseColumns[definition.row][index],
          height: poseRows[definition.row + 1] - poseRows[definition.row] }
      : { left: definition.action === "work" && index === 0 ? 790 : (definition.column + index) * 192,
          top: actionRows[definition.row],
          width: definition.action === "work" && index === 0 ? 170 : 192,
          height: actionRows[definition.row + 1] - actionRows[definition.row] };
    const { data, info } = await sharp(source).extract(tile).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
    let left = info.width, top = info.height, right = -1, bottom = -1;
    for (let y = 0; y < info.height; y++) {
      for (let x = 0; x < info.width; x++) {
        if (data[(y * info.width + x) * 4 + 3] < 160) continue;
        left = Math.min(left, x); top = Math.min(top, y);
        right = Math.max(right, x); bottom = Math.max(bottom, y);
      }
    }
    assert.ok(right > left && bottom > top, `${definition.action}/${direction} must have a complete sprite`);
    assert.ok(left > 0 && right < info.width - 1 && top > 0 && bottom < info.height - 1,
      `${definition.action}/${direction} touches a source boundary; do not ship clipped art`);
    const scale = corrected ? 120 / poseCell : 0.5;
    const crop = { left: Math.max(0, left - 3), top: Math.max(0, top - 3),
      width: Math.min(info.width - Math.max(0, left - 3), right - left + 7),
      height: Math.min(info.height - Math.max(0, top - 3), bottom - top + 7) };
    const width = Math.max(1, Math.round(crop.width * scale));
    const height = Math.max(1, Math.round(crop.height * scale));
    assert.ok(width <= 120 && height <= 116);
    const sprite = await sharp(data, { raw: info }).extract(crop)
      .resize(width, height, { kernel: "nearest" }).png().toBuffer();
    const png = await sharp({ create: { width: 128, height: 128, channels: 4, background: "#00000000" } })
      .composite([{ input: sprite, left: Math.floor((128 - width) / 2), top: 116 - height }])
      .png().toBuffer();
    assert.ok(png.length < 1_400_000);
    const name = `${definition.action}-${direction}-${definition.frame}.png`;
    await writeFile(resolve(output, "frames", name), png);
    const encoded = `data:image/png;base64,${png.toString("base64")}`;
    (clip.directions[direction] ??= []).push(encoded);
    validation.push({ name, width: 128, height: 128, bytes: png.length, source: corrected ? "chair-bed-corrected" : "original-actions" });
  }
}
for (const clip of Object.values(clips)) clip.frames = clip.directions.down;
const standing = Object.fromEntries(directions.map((direction) => [direction, { x: 0.5, y: 116 / 128 }]));
const seated = { down: { x: 0.5, y: 0.73 }, left: { x: 0.61, y: 0.73 },
  up: { x: 0.5, y: 0.73 }, right: { x: 0.39, y: 0.73 } };
const character = { id: "character-xiaochen-beichen-default", name: "小辰",
  image: clips.idle.frames[0], directionImages: Object.fromEntries(directions.map((direction) => [direction, clips.idle.directions[direction][0]])),
  contactPoints: { idle: standing, walk: standing, work: standing, exercise: standing,
    sit: seated, "work-seated": seated,
    lie: { down: { x: 0.5, y: 0.55 }, up: { x: 0.5, y: 0.9 },
      left: { x: 0.54, y: 0.4 }, right: { x: 0.46, y: 0.75 } } },
  animations: clips };
const pack = JSON.stringify({ format: "yichen-pixel-character", version: 1, character });
assert.ok(Buffer.byteLength(pack) <= 12 * 1024 * 1024);
await writeFile(resolve(output, "default-character.json"), `${pack}\n`);
await writeFile(resolve(output, "frame-validation.json"), `${JSON.stringify({ format: "yichen-pixel-character", frames: validation,
  package_bytes: Buffer.byteLength(pack), action_count: Object.keys(clips).length, direction_count: directions.length,
  visual_approval: "pending chair/bed rendering; structural validation is not visual acceptance" }, null, 2)}\n`);
console.log(JSON.stringify({ output, frames: validation.length, package_bytes: Buffer.byteLength(pack) }));
