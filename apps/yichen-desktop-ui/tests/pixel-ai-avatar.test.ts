import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { PixelAiAvatarControls } from "../src/modules/ai-avatar/pixel-ai-avatar-controls.js";
import { storePixelAiAvatarCharacter } from "../src/modules/ai-avatar/pixel-ai-avatar-import.js";
import { applyPixelAiAppearance } from "../src/modules/pixel-room/pixel-ai-appearance-view.js";
import {
  parseCharacterDefinition,
  parseCharacterPackage,
  resolveAvatarCharacter,
} from "../src/modules/pixel-room/scene/characters.js";
import type { CharacterDefinition as SceneCharacter } from "../src/modules/pixel-room/scene/types.js";
import type { WorldAssetPort } from "../src/modules/pixel-room/world-assets.js";
import type { CharacterDefinition } from "../src/modules/pixel-room/world-model.js";
import {
  parsePixelAiAvatarSnapshot,
  readNativePixelAiAvatar,
  selectNativePixelAiAvatar,
} from "../src/platform/pixel-ai-avatar-runtime.js";
import type { RemoteCapabilityCommandInvoker } from "../src/platform/remote-capability-runtime.js";

const PERSON = "a".repeat(64);
const WORKSPACE = "b".repeat(32);
const ASSET = "c".repeat(32);
const VERSION = "d".repeat(64);
const IMAGE = {
  kind: "asset" as const,
  assetRef: ASSET,
  width: 128,
  height: 128,
};
const CHARACTER: CharacterDefinition = {
  id: "my-ai-shape",
  ownerId: PERSON,
  name: "Independent AI",
  image: IMAGE,
  characterAnimations: {
    walk: {
      frames: [IMAGE],
      frameDurationMs: 1000,
      loop: true,
      directions: { right: [IMAGE] },
    },
  },
};
function response(character = CHARACTER) {
  return {
    source_owner_id: PERSON,
    workspace_id: WORKSPACE,
    content_version: VERSION,
    character_definition: character,
    default_selected: false,
  };
}

test("native AI shape snapshots require the authenticated owner/workspace and controlled image refs", () => {
  const shape = parsePixelAiAvatarSnapshot(response(), PERSON, WORKSPACE);
  assert.equal(shape.character, CHARACTER);
  assert.equal(shape.sourceOwnerId, PERSON);
  assert.throws(() => parsePixelAiAvatarSnapshot(response(), "e".repeat(64)));
  assert.throws(() =>
    parsePixelAiAvatarSnapshot(response(), PERSON, "f".repeat(32)),
  );
  assert.throws(() =>
    parsePixelAiAvatarSnapshot(
      response({ ...CHARACTER, ownerId: "e".repeat(64) }),
    ),
  );
  assert.throws(() =>
    parsePixelAiAvatarSnapshot(
      response({ ...CHARACTER, image: { ...IMAGE, width: 513 } }),
    ),
  );
  assert.throws(() =>
    parsePixelAiAvatarSnapshot(
      response({
        ...CHARACTER,
        image: {
          kind: "atlas",
          url: "/pixel-room/private.png",
          width: 128,
          height: 128,
          columns: 1,
          rows: 1,
          column: 0,
          row: 0,
        },
      }),
    ),
  );
});

test("selection IPC carries a CAS version and cannot replace the user's separate avatar settings", async () => {
  const calls: unknown[] = [];
  const invoke: RemoteCapabilityCommandInvoker = async <Request, Response>(
    native: string,
    command: string,
    payload: Request,
  ): Promise<Response> => {
    calls.push({ native, command, payload });
    return response() as Response;
  };
  const current = await readNativePixelAiAvatar(PERSON, invoke);
  await selectNativePixelAiAvatar(current, CHARACTER, invoke);
  assert.deepEqual(calls[0], {
    native: "pixel_ai_avatar_read",
    command: "personal.pixel_room.ai_avatar.read",
    payload: { person_id: PERSON },
  });
  const selection = calls[1] as {
    native: string;
    command: string;
    payload: Record<string, unknown>;
  };
  assert.equal(selection.native, "pixel_ai_avatar_select");
  assert.equal(selection.command, "personal.pixel_room.ai_avatar.select");
  assert.equal(selection.payload.expected_content_version, VERSION);
  assert.equal(selection.payload.character_definition, CHARACTER);
  assert.equal(selection.payload.person_id, PERSON);
  assert.match(String(selection.payload.mutation_id), /^[a-f0-9]{32}$/);
  assert.equal("mode_settings" in selection.payload, false);
});

test("AI render overlays preserve actor authority and are independent of the saved user character library", () => {
  const user = {
    id: "owner",
    sprite: "owner",
    name: "Owner A",
    accent: "#123456",
    characterId: "same-character",
  };
  assert.equal(applyPixelAiAppearance(user, CHARACTER), user);
  const ai = {
    ...user,
    id: "beichen:guest",
    sprite: "beichen:guest",
    name: "Guest Beichen",
  };
  const before = structuredClone(ai);
  const rendered = applyPixelAiAppearance(ai, CHARACTER, VERSION);
  assert.deepEqual(ai, before);
  assert.equal(rendered.name, "Guest Beichen");
  assert.equal(rendered.id, "beichen:guest");
  assert.equal(rendered.customImage, `asset:${ASSET}`);
  assert.equal(rendered.characterId, undefined);
  assert.equal(rendered.appearanceVersion, VERSION);
  assert.equal(
    rendered.animations?.walk?.directions?.right?.[0],
    `asset:${ASSET}`,
  );
  assert.equal(
    resolveAvatarCharacter(rendered, []).customImage,
    `asset:${ASSET}`,
  );
  const staleContactAvatar = {
    ...ai,
    characterId: CHARACTER.id,
    contactPoints: { sit: { down: { x: 0.9, y: 0.9 } } },
  };
  assert.equal(
    applyPixelAiAppearance(staleContactAvatar, CHARACTER).contactPoints,
    undefined,
  );
});

test("pixel avatar settings do not assume a default or enable upload without native state", () => {
  const html = renderToStaticMarkup(
    createElement(PixelAiAvatarControls, { personId: PERSON }),
  );
  assert.match(html, /class="pixel-ai-avatar-settings settings-group" aria-label="像素房间 AI 标准形象"/u);
  assert.match(html, /<strong>北辰中枢<\/strong>/u);
  assert.match(html, /role="status">本机形象不可用</u);
  assert.doesNotMatch(html, /小辰|形象模式/u);
  assert.match(html, /<button\b[^>]*disabled=""[^>]*>.*?上传形象<\/button>/su);
  assert.match(html, /accept="image\/png,\.png,application\/json,\.json" disabled=""/u);
  assert.match(html, /PNG 像素图或角色 JSON 动作组/u);
});

function defaultPackage(): SceneCharacter {
  const value = JSON.parse(
    readFileSync(
      "assets/ai-avatar/pixel-room/xiaochen/default-character.json",
      "utf8",
    ),
  ) as unknown;
  return parseCharacterPackage(value);
}

test("pixel avatar settings display the owner's native Xiaochen selection and enable upload", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const portable = defaultPackage();
  assert.match(portable.image, /^data:image\/png;base64,/u);
  assert.ok(portable.canvasSize);
  const size = portable.canvasSize;
  const png = Buffer.from(portable.image.slice("data:image/png;base64,".length), "base64");
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    addEventListener: dom.window.addEventListener.bind(dom.window),
    removeEventListener: dom.window.removeEventListener.bind(dom.window),
    isTauri: true,
    IS_REACT_ACT_ENVIRONMENT: true,
    createImageBitmap: async () => ({ ...size, close: () => {} }),
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const host = document.getElementById("root");
  assert.ok(host);
  const root = createRoot(host);
  const reads: string[] = [];
  mockIPC((native, args) => {
    const { request } = args as {
      request: { command: string; payload: Record<string, unknown> };
    };
    let data: unknown;
    if (native === "pixel_ai_avatar_read") {
      assert.equal(request.command, "personal.pixel_room.ai_avatar.read");
      assert.deepEqual(request.payload, { person_id: PERSON });
      reads.push("avatar");
      data = { ...response({
        id: portable.id, ownerId: PERSON, name: portable.name,
        image: { ...IMAGE, ...size },
      }), default_selected: true };
    } else {
      assert.equal(native, "personal_pixel_room_invoke");
      assert.equal(request.command, "personal.pixel_room.invoke");
      const { workspace_id, content_id, effect, action } = request.payload;
      assert.equal(workspace_id, WORKSPACE);
      assert.equal(content_id, "system.pixel_room");
      assert.equal(effect, "read_only");
      const arguments_ = request.payload.arguments as Record<string, unknown>;
      let payload: unknown;
      if (action === "pixel_room.source") {
        assert.deepEqual(arguments_, {});
        reads.push("source");
        payload = { workspace_id, source_owner_id: PERSON, source_owner_display_name: "Owner", has_world: true };
      } else {
        assert.equal(action, "pixel_room.image_read");
        assert.equal(arguments_.asset_id, ASSET);
        reads.push("image");
        const start = Number(arguments_.byte_offset);
        const end = Math.min(start + Number(arguments_.max_bytes), png.length);
        payload = {
          asset: { assetRef: ASSET, kind: "image", mimeType: "image/png", displayName: "default.png", sizeBytes: png.length },
          bytes_base64: png.subarray(start, end).toString("base64url"),
          next_byte_offset: end === png.length ? null : end,
        };
      }
      data = { content_id, action, data: payload };
    }
    return { ...request, outcome: { status: "succeeded", data } };
  });
  try {
    await act(async () => root.render(createElement(PixelAiAvatarControls, { personId: PERSON })));
    assert.match(host.textContent ?? "", /小辰/u);
    assert.equal(host.querySelector<HTMLInputElement>('input[type="file"]')?.disabled, false);
    assert.match(host.querySelector("img")?.getAttribute("src") ?? "", /^blob:/u);
    assert.deepEqual(reads.slice(0, 2), ["avatar", "source"]);
    assert.ok(reads.length > 2 && reads.slice(2).every((read) => read === "image"));
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  }
});

test("default Xiaochen is a portable version-one character with all four directions and seven standard actions", () => {
  const character = defaultPackage();
  assert.equal(character.id, "character-xiaochen-beichen-default");
  assert.deepEqual(
    Object.keys(character.animations ?? {}).sort(),
    ["exercise", "idle", "lie", "sit", "walk", "work", "work-seated"].sort(),
  );
  assert.deepEqual(
    Object.keys(character.directionImages ?? {}).sort(),
    ["up", "down", "left", "right"].sort(),
  );
  assert.ok(
    character.canvasSize &&
      character.canvasSize.width <= 512 &&
      character.canvasSize.height <= 512,
  );
  assert.match(character.image, /^data:image\/png;base64,/);
});

test("PNG import reuses one native attachment for repeated static and action frames before committing the selection", async () => {
  const image = defaultPackage().image;
  const character = parseCharacterDefinition({
    id: "test-import",
    name: "Static and actions",
    image,
    animations: {
      idle: {
        frames: [image],
        directions: { down: [image] },
        frameMs: 1000,
        playback: "loop",
      },
    },
  });
  const events: string[] = [];
  const assets: Pick<WorldAssetPort, "importImage"> = {
    async importImage(blob) {
      assert.equal(blob.type, "image/png");
      events.push("image");
      return {
        assetRef: ASSET,
        kind: "image",
        mimeType: "image/png",
        displayName: "frame.png",
        sizeBytes: blob.size,
        width: character.canvasSize?.width ?? 128,
        height: character.canvasSize?.height ?? 128,
        commit: async () => {
          events.push("commit");
        },
        release: () => {
          events.push("release");
        },
      };
    },
  };
  const current = parsePixelAiAvatarSnapshot(response());
  const next = await storePixelAiAvatarCharacter(
    current,
    character,
    assets,
    new AbortController().signal,
    async (before, definition) => {
      events.push("selection");
      assert.equal(before, current);
      assert.equal(definition.ownerId, PERSON);
      assert.equal(definition.image.kind, "asset");
      assert.equal(
        definition.characterAnimations?.idle?.frames[0]?.kind,
        "asset",
      );
      assert.equal(JSON.stringify(definition).includes("data:image"), false);
      return { ...current, character: definition };
    },
  );
  assert.equal(next.character.id, character.id);
  assert.deepEqual(events, ["image", "selection", "commit", "release"]);
});

test("failed native selection releases imported assets and never commits a new shape", async () => {
  const character = defaultPackage();
  const staticCharacter = parseCharacterDefinition({
    id: "test-static",
    name: "Static",
    image: character.image,
  });
  const events: string[] = [];
  const assets: Pick<WorldAssetPort, "importImage"> = {
    async importImage(blob) {
      return {
        assetRef: ASSET,
        kind: "image",
        mimeType: "image/png",
        displayName: "frame.png",
        sizeBytes: blob.size,
        width: 128,
        height: 128,
        commit: async () => {
          events.push("commit");
        },
        release: () => {
          events.push("release");
        },
      };
    },
  };
  const current = parsePixelAiAvatarSnapshot(response());
  await assert.rejects(
    storePixelAiAvatarCharacter(
      current,
      staticCharacter,
      assets,
      new AbortController().signal,
      async () => {
        throw new Error("pixel_room.ai_avatar_revision_conflict");
      },
    ),
    /revision_conflict/,
  );
  assert.deepEqual(events, ["release"]);
  assert.equal(current.character, CHARACTER);
});
