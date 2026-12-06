import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import {
  AI_AVATAR_MANAGED_MODEL_RUNTIME_FORMATS,
  AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION,
  isManagedAvatarModelSelectable,
  loadAiAvatarModelLibrary,
  managedAvatarModelId,
  managedAvatarPackageId,
  refreshAiAvatarModelLibrary,
} from "../src/modules/ai-avatar/model-library.js";

test("only formats backed by a real managed-resource runtime are selectable", () => {
  assert.equal(AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION, 1);
  assert.equal(
    isManagedAvatarModelSelectable("live2d", "live2d-cubism3", true),
    true,
  );
  assert.equal(isManagedAvatarModelSelectable("vrm3d", "vrm1", true), true);
  assert.equal(isManagedAvatarModelSelectable("vrm3d", "vrm0", true), true);
  assert.equal(
    isManagedAvatarModelSelectable("desktopPet", "codex-pet-v2", true),
    true,
  );
});

test("managed model ids round-trip without accepting paths or URL syntax", () => {
  assert.equal(managedAvatarModelId("custom-hiyori"), "managed.custom-hiyori");
  assert.equal(
    managedAvatarPackageId("managed.custom-hiyori"),
    "custom-hiyori",
  );
  assert.equal(managedAvatarPackageId("managed../outside"), null);
  assert.equal(managedAvatarPackageId("https://example.test/model"), null);
  assert.throws(() => managedAvatarModelId("../outside"));
});

test("all model-library dropdowns use the canonical managed model id", async () => {
  const panelSource = await readFile(
    path.join(
      process.cwd(),
      "apps/yichen-desktop-ui/src/modules/ai-avatar/ai-avatar-panel.tsx",
    ),
    "utf8",
  );
  assert.doesNotMatch(panelSource, /value=\{`managed:/);
  assert.equal(
    panelSource.match(/value=\{managedAvatarModelId\(model\.id\)\}/g)?.length,
    3,
  );
});

test("runtime readiness is required even after a format is registered", () => {
  assert.equal(
    isManagedAvatarModelSelectable("live2d", "live2d-cubism3", false),
    false,
  );
  assert.equal(
    isManagedAvatarModelSelectable("live2d", "live2d-cubism3", true),
    true,
  );
  assert.equal(
    (AI_AVATAR_MANAGED_MODEL_RUNTIME_FORMATS.live2d as Set<string>).add,
    undefined,
  );
});

test("automatic scans are cached and concurrent scans join one native job", async () => {
  const previousWindow = globalThis.window;
  const previousIsTauri = Object.getOwnPropertyDescriptor(
    globalThis,
    "isTauri",
  );
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  Object.defineProperty(globalThis, "isTauri", {
    value: true,
    configurable: true,
  });
  let calls = 0;
  const firstScan = { release: null as (() => void) | null };
  mockIPC(async (command, payload) => {
    assert.equal(command, "ai_avatar_model_library_refresh");
    assert.deepEqual(payload, { mode: "vrm3d" });
    calls += 1;
    if (calls === 1) {
      await new Promise<void>((resolve) => {
        firstScan.release = resolve;
      });
    }
    return {
      schemaVersion: AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION,
      mode: "vrm3d",
      models: [],
      rejected: [],
    };
  });
  try {
    const first = loadAiAvatarModelLibrary("vrm3d");
    const joined = refreshAiAvatarModelLibrary("vrm3d");
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.equal(calls, 1);
    firstScan.release?.();
    await Promise.all([first, joined]);

    await loadAiAvatarModelLibrary("vrm3d");
    assert.equal(calls, 1, "a panel remount should reuse the recent scan");
    await refreshAiAvatarModelLibrary("vrm3d");
    assert.equal(calls, 2, "the explicit refresh must bypass the cache");
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
    if (previousIsTauri === undefined) {
      Reflect.deleteProperty(globalThis, "isTauri");
    } else {
      Object.defineProperty(globalThis, "isTauri", previousIsTauri);
    }
  }
});
