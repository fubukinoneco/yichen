import assert from "node:assert/strict";
import test from "node:test";

import {
  browserVisualPreferencesStorage,
  defaultBrowserVisualPreferences,
  defaultInstanceVisualPreferences,
  destroyInstanceVisualPreferences,
  instanceVisualOwnerRef,
  instanceVisualPreferencesStorage,
  isBrowserVisualRef,
  isInstanceOwnedVisualRef,
  normalizeBrowserVisualPreferences,
  normalizeInstanceVisualPreferences,
} from "../src/design/instance-visual-preferences.js";

class MemoryStorage implements Storage {
  readonly values = new Map<string, string>();
  get length() {
    return this.values.size;
  }
  clear() {
    this.values.clear();
  }
  getItem(key: string) {
    return this.values.get(key) ?? null;
  }
  key(index: number) {
    return [...this.values.keys()][index] ?? null;
  }
  removeItem(key: string) {
    this.values.delete(key);
  }
  setItem(key: string, value: string) {
    this.values.set(key, value);
  }
}

test("instance appearance keeps viewport and subpage in independent identity scopes", () => {
  const originalStorage = Object.getOwnPropertyDescriptor(
    globalThis,
    "localStorage",
  );
  const originalDispatch = Object.getOwnPropertyDescriptor(
    globalThis,
    "dispatchEvent",
  );
  const storage = new MemoryStorage();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  Object.defineProperty(globalThis, "dispatchEvent", {
    configurable: true,
    value: () => true,
  });
  try {
    const personId = "d".repeat(64);
    const otherPersonId = "e".repeat(64);
    const ownerRef = instanceVisualOwnerRef("component", "instance-01");
    instanceVisualPreferencesStorage.save(personId, ownerRef, {
      windowOpacity: 0.8,
      viewport: {
        ...defaultInstanceVisualPreferences.viewport,
        color: "#112233",
      },
      subpage: {
        ...defaultInstanceVisualPreferences.subpage,
        color: "#445566",
      },
    });
    assert.equal(
      instanceVisualPreferencesStorage.load(personId, ownerRef).viewport.color,
      "#112233",
    );
    assert.equal(
      instanceVisualPreferencesStorage.load(personId, ownerRef).subpage.color,
      "#445566",
    );
    assert.deepEqual(
      instanceVisualPreferencesStorage.load(otherPersonId, ownerRef),
      defaultInstanceVisualPreferences,
    );
    instanceVisualPreferencesStorage.remove(personId, ownerRef);
    assert.equal(storage.length, 0);
  } finally {
    restoreGlobal("localStorage", originalStorage);
    restoreGlobal("dispatchEvent", originalDispatch);
  }
});

test("instance owner references reject paths and unbounded identifiers", () => {
  assert.throws(() => instanceVisualOwnerRef("component", "../private"));
  assert.throws(() => instanceVisualOwnerRef("component", "x".repeat(161)));
});

test("only actual instance owner kinds opt out of the unified system page style", () => {
  assert.equal(isInstanceOwnedVisualRef("component:journal-01"), true);
  assert.equal(isInstanceOwnedVisualRef("browser:browser-01"), false);
  assert.equal(isBrowserVisualRef("browser:browser-01"), true);
  assert.equal(isInstanceOwnedVisualRef("module:module-01"), true);
  assert.equal(
    isInstanceOwnedVisualRef("window:system.ai-conversation"),
    false,
  );
  assert.equal(isInstanceOwnedVisualRef("unknown:instance-01"), false);
});

test("legacy instance images migrate for both standard component surfaces", () => {
  const assetId = "visual-11111111111111111111111111111111";
  const normalized = normalizeInstanceVisualPreferences({
    viewport: {
      color: "#123456",
      imageAssetId: assetId,
      imageOpacity: 0.4,
    },
    subpage: {
      color: "#654321",
      textColor: "#abcdef",
      imageAssetId: assetId,
    },
  });
  assert.equal(normalized.viewport.mode, "image");
  assert.deepEqual(normalized.viewport.slideshow.assetIds, [assetId]);
  assert.equal(normalized.windowOpacity, 1);
  assert.equal(normalized.viewport.imageOpacity, 0.4);
  assert.equal(normalized.subpage.mode, "image");
  assert.deepEqual(normalized.subpage.slideshow.assetIds, [assetId]);
  assert.equal(normalized.subpage.color, "#654321");
  assert.equal(normalized.subpage.textColor, "#abcdef");
});

test("legacy dark instance defaults migrate while preserving cached images", () => {
  const assetId = "visual-22222222222222222222222222222222";
  const normalized = normalizeInstanceVisualPreferences({
    viewport: {
      color: "#272d31",
      textColor: "#f2f5f7",
      mode: "slideshow",
      slideshow: { assetIds: [assetId], intervalSeconds: 45, order: "random" },
    },
    subpage: {
      color: "#22282c",
      textColor: "#e8edf0",
    },
  });
  assert.equal(
    normalized.viewport.color,
    defaultInstanceVisualPreferences.viewport.color,
  );
  assert.equal(
    normalized.viewport.textColor,
    defaultInstanceVisualPreferences.viewport.textColor,
  );
  assert.equal(normalized.viewport.mode, "slideshow");
  assert.deepEqual(normalized.viewport.slideshow.assetIds, [assetId]);
  assert.equal(
    normalized.subpage.color,
    defaultInstanceVisualPreferences.subpage.color,
  );
  assert.equal(
    normalized.subpage.textColor,
    defaultInstanceVisualPreferences.subpage.textColor,
  );
});

test("browser appearance retains only bounded whole-window opacity", () => {
  assert.deepEqual(
    normalizeBrowserVisualPreferences({
      windowOpacity: 0.05,
      viewport: defaultInstanceVisualPreferences.viewport,
      subpage: defaultInstanceVisualPreferences.subpage,
    }),
    { ...defaultBrowserVisualPreferences, windowOpacity: 0.2 },
  );
});

test("destroy cleanup removes local preferences even when image storage is unavailable", async () => {
  const originalStorage = Object.getOwnPropertyDescriptor(
    globalThis,
    "localStorage",
  );
  const storage = new MemoryStorage();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    const personId = "f".repeat(64);
    const ownerRef = instanceVisualOwnerRef("browser", "browser-01");
    browserVisualPreferencesStorage.save(
      personId,
      ownerRef,
      defaultBrowserVisualPreferences,
    );
    assert.equal(storage.length, 1);
    await assert.rejects(
      destroyInstanceVisualPreferences(personId, ownerRef),
      /visual\.instance_cleanup_incomplete/,
    );
    assert.equal(storage.length, 0);
  } finally {
    restoreGlobal("localStorage", originalStorage);
  }
});

function restoreGlobal(
  key: "localStorage" | "dispatchEvent",
  descriptor: PropertyDescriptor | undefined,
) {
  if (descriptor === undefined) {
    Reflect.deleteProperty(globalThis, key);
  } else {
    Object.defineProperty(globalThis, key, descriptor);
  }
}
