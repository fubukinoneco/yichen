import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";

import { act, type ReactNode } from "react";

import {
  browserVisualPreferencesStorage,
  defaultInstanceVisualPreferences,
  instanceVisualPreferencesStorage,
} from "../src/design/instance-visual-preferences.js";
import { useInstanceWindowStyles } from "../src/design/instance-visual-style.js";
import type { VisualBackgroundAppearance } from "../src/design/visual-preferences.js";
import {
  activeVisualAssetId,
  useVisualSlideshowClock,
} from "../src/design/visual-slideshow.js";
import type { DesktopWindowRecord } from "../src/windows/window-state.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const first = "a".repeat(64);
const second = "b".repeat(64);
const firstAsset = `visual-${"1".repeat(32)}`;
const secondAsset = `visual-${"2".repeat(32)}`;

test("window appearance is cached by owner, not by frame geometry or array identity", async (context) => {
  await withDom(async (doc, render) => {
    const rich = instanceVisualPreferencesStorage;
    const browsers = browserVisualPreferencesStorage;
    const richReads = context.mock.method(rich, "load");
    const browserReads = context.mock.method(browsers, "load");
    rich.save(first, "module:system.notebook:one", {
      ...defaultInstanceVisualPreferences,
      windowOpacity: 0.31,
    });
    rich.save(first, "module:system.notebook:two", {
      ...defaultInstanceVisualPreferences,
      windowOpacity: 0.42,
    });
    rich.save(second, "module:system.notebook:two", {
      ...defaultInstanceVisualPreferences,
      windowOpacity: 0.53,
    });
    browsers.save(first, "browser:one", { windowOpacity: 0.65 });
    browsers.save(first, "browser:two", { windowOpacity: 0.76 });
    browsers.save(second, "browser:two", { windowOpacity: 0.87 });

    function View({
      personId,
      windows,
    }: Readonly<{
      personId: string;
      windows: readonly DesktopWindowRecord[];
    }>) {
      const styles = useInstanceWindowStyles(personId, windows);
      return (
        <output
          style={styles.notebook?.surface}
          data-rich-opacity={styles.notebook?.opacityPercent}
          data-browser-opacity={styles.browser?.opacityPercent}
          data-rich-text={styles.notebook?.surface.color}
        />
      );
    }
    const output = () => doc.querySelector("output")?.dataset;
    const richColor = () =>
      doc
        .querySelector("output")
        ?.style.getPropertyValue("--instance-visual-color") ?? "";
    let windows = [notebookWindow("one"), browserWindow("one")];
    await render(<View personId={first} windows={windows} />);
    assert.equal(output()?.richOpacity, "31");
    assert.equal(output()?.browserOpacity, "65");
    assert.match(richColor(), /^var\(--visual-systemSubpage-color, /u);
    assert.match(
      output()?.richText ?? "",
      /^var\(--visual-systemSubpage-text, /u,
    );

    for (let x = 1; x <= 5; x++) {
      windows = windows.map((window) => ({
        ...window,
        rect: { ...window.rect, x, width: 640 + x },
      }));
      await render(<View personId={first} windows={windows} />);
    }
    assert.equal(richReads.mock.callCount(), 1);
    assert.equal(browserReads.mock.callCount(), 1);

    windows = [notebookWindow("two"), browserWindow("two")];
    await render(<View personId={first} windows={windows} />);
    assert.equal(output()?.richOpacity, "42");
    assert.equal(output()?.browserOpacity, "76");
    await render(<View personId={second} windows={windows} />);
    assert.equal(output()?.richOpacity, "53");
    assert.equal(output()?.browserOpacity, "87");
    assert.equal(richReads.mock.callCount(), 3);
    assert.equal(browserReads.mock.callCount(), 3);

    await act(async () => {
      rich.save(first, "module:system.notebook:two", {
        ...defaultInstanceVisualPreferences,
        windowOpacity: 0.2,
      });
      browsers.save(second, "browser:one", { windowOpacity: 0.2 });
    });
    assert.equal(
      richReads.mock.callCount(),
      3,
      "other identities and owners cannot invalidate the view",
    );
    assert.equal(browserReads.mock.callCount(), 3);
    await act(async () => {
      rich.save(second, "module:system.notebook:two", {
        ...defaultInstanceVisualPreferences,
        windowOpacity: 0.69,
        viewport: {
          ...defaultInstanceVisualPreferences.viewport,
          color: "#123456",
          textColor: "#ffffff",
        },
      });
    });
    assert.equal(
      richReads.mock.callCount(),
      4,
      "the current owner still responds to appearance changes",
    );
    assert.equal(output()?.richOpacity, "69");
    assert.equal(richColor(), "#123456");
    assert.equal(output()?.richText, "#ffffff");
  });
});

test("an equivalent slideshow array keeps its running clock until the interval or enabled state changes", async (context) => {
  await withDom(async (doc, render) => {
    context.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000 });
    let renders = 0;
    function Clock({
      interval,
      enabled,
    }: Readonly<{ interval: number; enabled: boolean }>) {
      renders++;
      const appearance: VisualBackgroundAppearance = {
        ...defaultInstanceVisualPreferences.viewport,
        mode: "slideshow",
        slideshow: {
          assetIds: [firstAsset, secondAsset],
          intervalSeconds: interval,
          order: "sequential",
        },
      };
      const now = useVisualSlideshowClock([appearance], enabled);
      return (
        <output
          data-clock={now}
          data-asset={activeVisualAssetId(appearance, "test", now) ?? undefined}
        />
      );
    }
    const output = () => doc.querySelector("output")?.dataset;
    const tick = async (duration: number) => {
      await act(async () => {
        context.mock.timers.tick(duration);
      });
    };

    await render(<Clock interval={10} enabled />);
    assert.equal(output()?.clock, "1000");
    assert.equal(output()?.asset, firstAsset);
    await tick(2_000);
    await render(<Clock interval={10} enabled />);
    assert.equal(
      output()?.clock,
      "1000",
      "equivalent arrays do not restart the clock",
    );
    await tick(7_020);
    assert.equal(output()?.clock, "10020");
    assert.equal(output()?.asset, secondAsset);

    await render(<Clock interval={30} enabled />);
    assert.equal(output()?.asset, firstAsset);
    await tick(10_000);
    assert.equal(output()?.clock, "10020", "the old 10s timer was cancelled");
    await tick(10_000);
    assert.equal(output()?.clock, "30020");
    assert.equal(output()?.asset, secondAsset);
    await render(<Clock interval={30} enabled={false} />);
    assert.equal(output()?.clock, "0");
    const count = renders;
    await tick(30_000);
    assert.equal(renders, count, "disabling clears the pending timer");
    await render(<Clock interval={30} enabled />);
    assert.equal(output()?.clock, "60020");
    assert.equal(output()?.asset, firstAsset);
  });
});

const frame = {
  title: "Fixture",
  rect: { x: 40, y: 40, width: 640, height: 480 },
  minWidth: 420,
  minHeight: 260,
  desktopId: "desktop.main",
  hidden: false,
  zIndex: 1,
  maximized: false,
  restoreRect: null,
  maxWidth: null,
  maxHeight: null,
  resizable: true,
  locked: true,
};

function notebookWindow(instanceId: string): DesktopWindowRecord {
  return {
    ...frame,
    id: "notebook",
    kind: "fixed_module",
    contextRef: "system.notebook",
    moduleInstance: {
      instanceId,
      binding: { kind: "library" },
      presentation: "full",
    },
  };
}

function browserWindow(contextRef: string): DesktopWindowRecord {
  return {
    ...frame,
    id: "browser",
    kind: "browser",
    contextRef,
    browserUrl: null,
  };
}

async function withDom(
  body: (
    doc: Document,
    render: (node: ReactNode) => Promise<void>,
  ) => Promise<void>,
) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", {
    url: "https://fixture.invalid/",
  });
  const descriptors = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    localStorage: dom.window.localStorage,
    addEventListener: dom.window.addEventListener.bind(dom.window),
    removeEventListener: dom.window.removeEventListener.bind(dom.window),
    dispatchEvent: dom.window.dispatchEvent.bind(dom.window),
    CustomEvent: dom.window.CustomEvent,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    descriptors.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, {
      configurable: true,
      writable: true,
      value,
    });
  }
  const { createRoot } = await import("react-dom/client");
  const doc: Document = dom.window.document;
  const container = doc.getElementById("root");
  assert.ok(container);
  const root = createRoot(container);
  try {
    await body(doc, async (node) => {
      await act(async () => root.render(node));
    });
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of descriptors) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
}
