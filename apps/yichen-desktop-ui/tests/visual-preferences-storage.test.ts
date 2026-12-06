import assert from "node:assert/strict";
import test from "node:test";

import { applyColorTheme, COLOR_THEMES, resolveConversationBubbleColors } from "../src/design/color-themes.js";
import {
  defaultGlobalVisualSurfaces,
  defaultVisualPreferences,
  resolveGlobalVisualSurfaces,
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
      conversationBubbleColors: { assistant: "#234567", user: "#fbeeca" },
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
      conversationBubbleColors: { assistant: "#234567", user: "#fbeeca" },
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
      conversationBubbleColors: COLOR_THEMES[0].conversationBubbleColors,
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

test("v6 retires only a persisted legacy palette and retains wallpaper, motion, and other data", (context) => {
  const storage = new MemoryStorage();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  context.after(() => {
    if (original === undefined)
      Reflect.deleteProperty(globalThis, "localStorage");
    else Object.defineProperty(globalThis, "localStorage", original);
  });
  const personId = "e".repeat(64);
  const otherPersonId = "f".repeat(64);
  const key = `yichen.visual-preferences.v1.${personId}`;
  const slideshow = {
    assetIds: [`visual-${"1".repeat(32)}`, `visual-${"2".repeat(32)}`],
    intervalSeconds: 30,
    order: "random" as const,
  };
  const previous = {
    schemaVersion: 5,
    theme: "liuli",
    reduceMotion: true,
    surfaces: {
      desktop: {
        color: "#123456",
        textColor: "#abcdef",
        mode: "slideshow",
        imageOpacity: 0.62,
        slideshow,
      },
      taskbar: { color: "#255b68", textColor: "#f1f2f3" },
      identity: { color: "#222222", textColor: "#eeeeee" },
      workspace: { color: "#325b61", textColor: "#aaaaaa" },
      systemSubpage: { color: "#887766", textColor: "#fafafa" },
    },
  };
  storage.setItem(key, JSON.stringify(previous));
  storage.setItem(
    `yichen.instance-visual.v1.${personId}.component:fixture`,
    "instance-record",
  );
  storage.setItem(
    `yichen.visual-preferences.v1.${otherPersonId}`,
    JSON.stringify(previous),
  );
  const before = new Map(storage.values);
  const migrated = visualPreferencesStorage.load(personId);
  assert.deepEqual(migrated, {
    schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
    theme: "default",
    reduceMotion: true,
    conversationBubbleColors: COLOR_THEMES[0].conversationBubbleColors,
    surfaces: {
      ...defaultGlobalVisualSurfaces,
      desktop: {
        ...defaultGlobalVisualSurfaces.desktop,
        mode: "slideshow",
        imageOpacity: 0.62,
        slideshow,
      },
    },
  });
  assert.deepEqual(visualPreferencesStorage.load(personId), migrated);
  assert.deepEqual(
    storage.values,
    before,
    "migration reads only this identity's global preferences",
  );

  const chosen = applyColorTheme(migrated, "liuli");
  const surfaces = resolveGlobalVisualSurfaces(chosen);
  const custom = {
    ...chosen,
    surfaces: {
      ...surfaces,
      identity: { ...surfaces.identity, color: "#fedcba" },
    },
  };
  visualPreferencesStorage.save(personId, custom);
  assert.deepEqual(visualPreferencesStorage.load(personId), custom);
  assert.equal(
    JSON.parse(storage.getItem(key) ?? "null")?.schemaVersion,
    VISUAL_PREFERENCES_SCHEMA_VERSION,
  );
  assert.deepEqual(
    visualPreferencesStorage.load(personId),
    custom,
    "v6 custom colors are not reset after reload",
  );
});

test("a v6 saved theme keeps its customized surfaces and inherits only missing or invalid bubble colors", (context) => {
  const storage = new MemoryStorage();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: storage });
  context.after(() => {
    if (original === undefined) Reflect.deleteProperty(globalThis, "localStorage");
    else Object.defineProperty(globalThis, "localStorage", original);
  });
  const personId = "d".repeat(64);
  const key = `yichen.visual-preferences.v1.${personId}`;
  const mint = resolveGlobalVisualSurfaces(applyColorTheme(defaultVisualPreferences, "cream-mint"));
  const surfaces = { ...mint, taskbar: { color: "#b0c1b3", textColor: "#000000" } };
  const raw = JSON.stringify({
    schemaVersion: 6,
    reduceMotion: true,
    surfaces,
    conversationBubbleColors: { assistant: "#E6E0EC", user: "invalid" },
  });
  storage.setItem(key, raw);
  const loaded = visualPreferencesStorage.load(personId);
  assert.deepEqual(resolveGlobalVisualSurfaces(loaded), surfaces);
  assert.deepEqual(resolveConversationBubbleColors(loaded, surfaces.systemSubpage), {
    assistant: "#e6e0ec",
    user: COLOR_THEMES[1].conversationBubbleColors.user,
  });
  assert.equal(storage.getItem(key), raw);
});

test("a new identity honors the operating system's reduced motion preference", (context) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "matchMedia");
  Object.defineProperty(globalThis, "matchMedia", {
    configurable: true,
    value: (query: string) => ({
      matches: query === "(prefers-reduced-motion: reduce)",
    }),
  });
  context.after(() => {
    if (original === undefined)
      Reflect.deleteProperty(globalThis, "matchMedia");
    else Object.defineProperty(globalThis, "matchMedia", original);
  });
  assert.deepEqual(visualPreferencesStorage.load("c".repeat(64)), {
    ...defaultVisualPreferences,
    reduceMotion: true,
  });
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
