import assert from "node:assert/strict";
import test from "node:test";

import {
  defaultGlobalVisualSurfaces,
  VISUAL_PREFERENCES_SCHEMA_VERSION,
} from "../src/design/visual-preferences.js";
import { visualPreferencesStorage } from "../src/platform/visual-preferences-storage.js";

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

test("visual preferences remain isolated by person identity", () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const storage = new MemoryStorage();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    const firstPerson = "a".repeat(64);
    const secondPerson = "b".repeat(64);
    visualPreferencesStorage.save(firstPerson, {
      theme: "liuli",
      reduceMotion: true,
      surfaces: {
        ...defaultGlobalVisualSurfaces,
        desktop: {
          ...defaultGlobalVisualSurfaces.desktop,
          color: "#123456",
        },
      },
    });

    assert.deepEqual(visualPreferencesStorage.load(firstPerson), {
      schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
      theme: "liuli",
      reduceMotion: true,
      surfaces: {
        ...defaultGlobalVisualSurfaces,
        desktop: {
          ...defaultGlobalVisualSurfaces.desktop,
          color: "#123456",
        },
      },
    });
    assert.deepEqual(visualPreferencesStorage.load(secondPerson), {
      schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
      theme: "default",
      reduceMotion: false,
      surfaces: defaultGlobalVisualSurfaces,
    });
    assert.equal(storage.length, 1);
  } finally {
    if (original === undefined) {
      Reflect.deleteProperty(globalThis, "localStorage");
    } else {
      Object.defineProperty(globalThis, "localStorage", original);
    }
  }
});

test("invalid person identifiers fall back without exposing a shared key", () => {
  assert.deepEqual(visualPreferencesStorage.load("shared"), {
    schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
    theme: "default",
    reduceMotion: false,
    surfaces: defaultGlobalVisualSurfaces,
  });
});

test("legacy motion-only preferences migrate to bounded appearance defaults", () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const storage = new MemoryStorage();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    const personId = "c".repeat(64);
    storage.setItem(
      `yichen.visual-preferences.v1.${personId}`,
      JSON.stringify({ reduceMotion: true }),
    );
    assert.deepEqual(visualPreferencesStorage.load(personId), {
      schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
      theme: "default",
      reduceMotion: true,
      surfaces: defaultGlobalVisualSurfaces,
    });
  } finally {
    if (original === undefined) {
      Reflect.deleteProperty(globalThis, "localStorage");
    } else {
      Object.defineProperty(globalThis, "localStorage", original);
    }
  }
});

test("preference write failures are reported instead of silently reverting to color", () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      setItem() {
        throw new Error("quota unavailable");
      },
    },
  });
  try {
    assert.throws(
      () =>
        visualPreferencesStorage.save("d".repeat(64), {
          reduceMotion: false,
          surfaces: defaultGlobalVisualSurfaces,
        }),
      /quota unavailable/,
    );
  } finally {
    if (original === undefined) {
      Reflect.deleteProperty(globalThis, "localStorage");
    } else {
      Object.defineProperty(globalThis, "localStorage", original);
    }
  }
});
