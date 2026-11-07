import assert from "node:assert/strict";
import test from "node:test";

import {
  CODEX_PET_ATLAS_COLUMNS,
  CODEX_PET_ATLAS_HEIGHT,
  CODEX_PET_ATLAS_ROWS,
  CODEX_PET_ATLAS_WIDTH,
  CODEX_PET_CELL_HEIGHT,
  CODEX_PET_CELL_WIDTH,
  CODEX_PET_LOOK_CELLS,
  CODEX_PET_LOOK_DIRECTION_NAMES,
  CODEX_PET_STANDARD_ROW_NAMES,
  CODEX_PET_STANDARD_ROWS,
  DESKTOP_PET_ACTION_CUES,
  resolveCodexPetLookDirection,
  resolveDesktopPetAction,
  validateCodexPetManifest,
  validateCodexPetSpritesheetDescriptor,
  validateDesktopPetPack,
  validateYichenDesktopActionsMetadata,
} from "../src/modules/ai-avatar/desktop-pet-pack.js";

const VALID_MANIFEST = {
  id: "xiaochen",
  displayName: "Mint Ponytail",
  description: "A compact anime-style desktop companion.",
  spriteVersionNumber: 2,
  spritesheetPath: "spritesheet.webp",
};

const VALID_WEBP_DESCRIPTOR = {
  fileName: "spritesheet.webp",
  width: 1536,
  height: 2288,
  mimeType: "image/webp",
};

test("Codex v2 geometry and every canonical row stay exact", () => {
  assert.equal(CODEX_PET_CELL_WIDTH, 192);
  assert.equal(CODEX_PET_CELL_HEIGHT, 208);
  assert.equal(CODEX_PET_ATLAS_COLUMNS, 8);
  assert.equal(CODEX_PET_ATLAS_ROWS, 11);
  assert.equal(CODEX_PET_ATLAS_WIDTH, 1536);
  assert.equal(CODEX_PET_ATLAS_HEIGHT, 2288);
  assert.deepEqual(CODEX_PET_STANDARD_ROW_NAMES, [
    "idle",
    "running-right",
    "running-left",
    "waving",
    "jumping",
    "failed",
    "waiting",
    "running",
    "review",
  ]);
  assert.deepEqual(
    Object.fromEntries(
      CODEX_PET_STANDARD_ROW_NAMES.map((name) => [
        name,
        [
          CODEX_PET_STANDARD_ROWS[name].rowIndex,
          CODEX_PET_STANDARD_ROWS[name].usedColumns,
          CODEX_PET_STANDARD_ROWS[name].frameDurationsMs.length,
        ],
      ]),
    ),
    {
      idle: [0, 6, 6],
      "running-right": [1, 8, 8],
      "running-left": [2, 8, 8],
      waving: [3, 4, 4],
      jumping: [4, 5, 5],
      failed: [5, 8, 8],
      waiting: [6, 6, 6],
      running: [7, 6, 6],
      review: [8, 6, 6],
    },
  );
});

test("all 16 clockwise look directions map to the two Codex v2 look rows", () => {
  assert.equal(CODEX_PET_LOOK_DIRECTION_NAMES.length, 16);
  assert.equal(CODEX_PET_LOOK_CELLS.length, 16);
  assert.deepEqual(resolveCodexPetLookDirection("000"), {
    direction: "000",
    rowIndex: 9,
    columnIndex: 0,
  });
  assert.deepEqual(resolveCodexPetLookDirection("157.5"), {
    direction: "157.5",
    rowIndex: 9,
    columnIndex: 7,
  });
  assert.deepEqual(resolveCodexPetLookDirection("180"), {
    direction: "180",
    rowIndex: 10,
    columnIndex: 0,
  });
  assert.deepEqual(resolveCodexPetLookDirection("337.5"), {
    direction: "337.5",
    rowIndex: 10,
    columnIndex: 7,
  });
  assert.equal(resolveCodexPetLookDirection("../idle"), null);
  assert.equal(resolveCodexPetLookDirection(90), null);
});

test("a canonical Codex v2 WebP package works without Yichen metadata", () => {
  const result = validateDesktopPetPack({
    petJson: JSON.stringify(VALID_MANIFEST),
    spritesheet: VALID_WEBP_DESCRIPTOR,
  });
  assert.equal(result.ok, true);
  if (!result.ok) return;

  assert.equal(result.value.desktopActionsSource, "codex-v2-fallback");
  assert.deepEqual(result.value.desktopActions, {
    schemaVersion: 1,
    rowMappings: {},
  });
  assert.equal(resolveDesktopPetAction("roam-left")?.row, "running-left");
  assert.equal(resolveDesktopPetAction("climb-window")?.row, "jumping");
  assert.equal(resolveDesktopPetAction("grab")?.row, "waiting");
  assert.equal(resolveDesktopPetAction("drag-right")?.row, "running-right");
  assert.equal(resolveDesktopPetAction("throw")?.row, "jumping");
  assert.equal(resolveDesktopPetAction("recover")?.row, "failed");
  assert.deepEqual(resolveDesktopPetAction("reply"), {
    cue: "reply",
    row: "waving",
    rowIndex: 3,
    usedColumns: 4,
    frameDurationsMs: [140, 140, 140, 280],
    playback: "loop",
    mouthMode: "fixed-open",
  });
});

test("canonical PNG packages are accepted only with exact atlas metadata", () => {
  const manifest = {
    ...VALID_MANIFEST,
    spritesheetPath: "spritesheet.png",
  };
  const valid = validateDesktopPetPack({
    petJson: manifest,
    spritesheet: {
      fileName: "spritesheet.png",
      width: 1536,
      height: 2288,
      mimeType: "image/png",
    },
  });
  assert.equal(valid.ok, true);

  const invalid = validateCodexPetSpritesheetDescriptor(
    {
      fileName: "../spritesheet.png",
      width: 1536,
      height: 1872,
      mimeType: "image/png",
    },
    "spritesheet.png",
  );
  assert.equal(invalid.ok, false);
  if (invalid.ok) return;
  assert.deepEqual(
    invalid.errors.map((entry) => entry.field),
    ["spritesheet.fileName", "spritesheet.height", "spritesheet.mimeType"],
  );
});

test("optional desktop-actions is a strict row-only adapter", () => {
  const metadata = {
    schemaVersion: 1,
    rowMappings: {
      "climb-window": "running",
      grab: "idle",
      speaking: "review",
    },
  };
  const validation = validateYichenDesktopActionsMetadata(metadata);
  assert.equal(validation.ok, true);
  assert.equal(
    resolveDesktopPetAction("climb-window", metadata)?.row,
    "running",
  );
  assert.equal(resolveDesktopPetAction("grab", metadata)?.row, "idle");
  assert.deepEqual(resolveDesktopPetAction("speaking", metadata), {
    cue: "speaking",
    row: "review",
    rowIndex: 8,
    usedColumns: 6,
    frameDurationsMs: [150, 150, 150, 150, 150, 280],
    playback: "loop",
    mouthMode: "fixed-open",
  });

  const pack = validateDesktopPetPack({
    petJson: VALID_MANIFEST,
    spritesheet: VALID_WEBP_DESCRIPTOR,
    desktopActionsJson: JSON.stringify(metadata),
  });
  assert.equal(pack.ok, true);
  if (pack.ok) {
    assert.equal(pack.value.desktopActionsSource, "desktop-actions.json");
  }
});

test("fixed action cues never resolve paths, commands, or unknown actions", () => {
  assert.equal(new Set(DESKTOP_PET_ACTION_CUES).size, 20);
  assert.equal(resolveDesktopPetAction("../../run"), null);
  assert.equal(resolveDesktopPetAction("execute-command"), null);
  assert.equal(resolveDesktopPetAction({ cue: "jump" }), null);

  for (const metadata of [
    {
      schemaVersion: 1,
      rowMappings: { "execute-command": "idle" },
    },
    {
      schemaVersion: 1,
      rowMappings: { speaking: "../../payload" },
    },
    {
      schemaVersion: 1,
      rowMappings: { speaking: { command: "calc.exe" } },
    },
    {
      schemaVersion: 1,
      rowMappings: {},
      executable: "payload.js",
    },
  ]) {
    assert.equal(validateYichenDesktopActionsMetadata(metadata).ok, false);
    assert.equal(resolveDesktopPetAction("speaking", metadata), null);
  }
});

test("manifest validation strips unknown data and blocks arbitrary asset paths", () => {
  const valid = validateCodexPetManifest({
    ...VALID_MANIFEST,
    ignored: {
      command: "open",
      executable: "payload.js",
    },
  });
  assert.equal(valid.ok, true);
  if (valid.ok) {
    assert.equal("ignored" in valid.value, false);
  }

  for (const manifest of [
    { ...VALID_MANIFEST, id: "../pet" },
    { ...VALID_MANIFEST, spriteVersionNumber: 1 },
    { ...VALID_MANIFEST, spritesheetPath: "../spritesheet.webp" },
    { ...VALID_MANIFEST, spritesheetPath: "https://example.test/pet.webp" },
    { ...VALID_MANIFEST, displayName: "unsafe\u202ename" },
  ]) {
    assert.equal(validateCodexPetManifest(manifest).ok, false);
  }
});

test("malformed and hostile objects fail closed without throwing", () => {
  const hostile = new Proxy(
    {},
    {
      has() {
        throw new Error("hostile has trap");
      },
      ownKeys() {
        throw new Error("hostile ownKeys trap");
      },
      getOwnPropertyDescriptor() {
        throw new Error("hostile descriptor trap");
      },
      get() {
        throw new Error("hostile getter");
      },
    },
  );

  for (const input of [
    null,
    [],
    "{broken",
    "[]",
    "",
    " ".repeat(65 * 1024),
    hostile,
  ]) {
    assert.doesNotThrow(() => validateCodexPetManifest(input));
    assert.equal(validateCodexPetManifest(input).ok, false);
  }

  assert.doesNotThrow(() =>
    validateDesktopPetPack({
      petJson: hostile,
      spritesheet: hostile,
      desktopActionsJson: hostile,
    }),
  );
  assert.equal(
    validateDesktopPetPack({
      petJson: hostile,
      spritesheet: hostile,
      desktopActionsJson: hostile,
    }).ok,
    false,
  );
});
