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
  migrateBrowserVisualPreferences,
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

test("rebuilt browser instance ignores legacy opacity and leaves other owners on their existing keys", async () => {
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
    const personId = "a".repeat(64);
    const otherPersonId = "b".repeat(64);
    const instanceId = "browser-0000000000000001";
    const browser = instanceVisualOwnerRef("browser", instanceId);
    const oldPrefix = `yichen.instance-visual.v1.${personId}.`;
    const legacyValue = JSON.stringify({ schemaVersion: 2, windowOpacity: 0.35 });
    const oldBrowserKey = `${oldPrefix}${browser}`;
    const browserKey = `yichen.browser-instance-visual.v2.${personId}.${browser}`;
    storage.setItem(oldBrowserKey, legacyValue);
    for (const kind of ["component", "module"] as const) {
      const owner = instanceVisualOwnerRef(kind, instanceId);
      storage.setItem(`${oldPrefix}${owner}`, legacyValue);
      assert.equal(
        instanceVisualPreferencesStorage.load(personId, owner).windowOpacity,
        0.35,
      );
      instanceVisualPreferencesStorage.save(personId, owner, {
        ...defaultInstanceVisualPreferences,
        windowOpacity: 0.6,
      });
      const saved = storage.getItem(`${oldPrefix}${owner}`);
      assert.notEqual(saved, null);
      assert.deepEqual(
        JSON.parse(saved ?? ""),
        { ...defaultInstanceVisualPreferences, windowOpacity: 0.6 },
      );
    }

    assert.deepEqual(
      browserVisualPreferencesStorage.load(personId, browser),
      defaultBrowserVisualPreferences,
    );
    await migrateBrowserVisualPreferences(personId, instanceId);
    assert.equal(storage.getItem(browserKey), null);

    browserVisualPreferencesStorage.save(personId, browser, {
      windowOpacity: 0.55,
    });
    assert.equal(
      browserVisualPreferencesStorage.load(personId, browser).windowOpacity,
      0.55,
    );
    assert.equal(
      storage.getItem(browserKey),
      JSON.stringify({ schemaVersion: 2, windowOpacity: 0.55 }),
    );
    assert.deepEqual(
      browserVisualPreferencesStorage.load(otherPersonId, browser),
      defaultBrowserVisualPreferences,
    );
    browserVisualPreferencesStorage.remove(personId, browser);
    assert.equal(storage.getItem(browserKey), null);
    assert.equal(storage.getItem(oldBrowserKey), legacyValue);
    assert.equal(storage.length, 3);
  } finally {
    restoreGlobal("localStorage", originalStorage);
  }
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
