import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";
import { BrowserAppearanceEditor } from "../src/components/browser/browser-appearance-editor.js";
import {
  BrowserWindowView,
  browserSurfaceFailureMessage,
  browserWindowProjectionChanged,
  subtractBrowserSurfaceOccluders,
  visibleBrowserSurfaceRegions,
} from "../src/components/browser/browser-window-view.js";
import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";
import {
  browserVisualPreferencesStorage,
  instanceVisualOwnerRef,
} from "../src/design/instance-visual-preferences.js";
import { useInstanceWindowStyles } from "../src/design/instance-visual-style.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { WindowContentHost } from "../src/ui/window-layer.js";
import type { DesktopWindowRecord } from "../src/windows/window-state.js";

test("native browser creation failures distinguish profile and runtime safety without showing raw details", () => {
  const traceId = "a".repeat(32);
  const runtimeError = (code: string) => new DesktopRuntimeError(code, traceId);
  assert.match(browserSurfaceFailureMessage(runtimeError("browser.storage_owner_invalid")), /资料目录未通过安全校验/);
  assert.match(browserSurfaceFailureMessage(runtimeError("webview2.profile_runtime_downgrade_rejected")), /需要较新的网页运行库/);
  assert.match(browserSurfaceFailureMessage(runtimeError("webview2.controller_unavailable")), /本机网页运行库未能启动或未通过校验/);
  const untrusted = "C:/private/site-data";
  assert.doesNotMatch(browserSurfaceFailureMessage(runtimeError(untrusted)), /private/);
  assert.doesNotMatch(browserSurfaceFailureMessage(new Error(untrusted)), /private/);
});

test("unrelated browser runtime snapshots do not refresh a stable window projection", () => {
  const projection = {
    browserInstanceId: "browser-0000000000000001",
    currentUrl: "https://example.com/",
    title: "Example",
  };
  assert.equal(browserWindowProjectionChanged(null, projection), true);
  assert.equal(browserWindowProjectionChanged(projection, projection), false);
  assert.equal(
    browserWindowProjectionChanged(projection, {
      ...projection,
      title: "Updated title",
    }),
    true,
  );
});

test("browser surface exposes only its secondary address row", () => {
  const html = renderToStaticMarkup(
    <BrowserWindowView
      browserInstanceId="browser-0000000000000001"
      initialUrl="https://example.com/"
    />,
  );

  assert.match(html, /class="browser-window-toolbar"/);
  assert.match(html, /aria-label="网页地址"/);
  assert.match(html, /aria-label="跳转"/);
  assert.doesNotMatch(html, /aria-label="刷新网页"/);
  assert.doesNotMatch(html, /aria-label="打开完整页面"/);
  assert.doesNotMatch(html, /aria-label="关闭浏览器窗口"/);
  assert.equal((html.match(/class="browser-window-toolbar"/g) ?? []).length, 1);
  assert.match(html, /网页视图仅在易辰桌面客户端中运行/);
  assert.doesNotMatch(html, /iframe/);
});

test("browser appearance is limited to whole-window opacity", () => {
  const html = renderToStaticMarkup(
    <BrowserAppearanceEditor
      personId={"a".repeat(64)}
      browserInstanceId="browser-0000000000000001"
      disabled={false}
    />,
  );
  assert.match(html, /视窗整体透明度/);
  assert.match(html, /不接受自定义底色、背景图片或字体颜色/);
  assert.doesNotMatch(html, /type="color"|单图|幻灯片|添加图片/);
});

test("browser owner opacity projects unchanged into a full-page window host", () => {
  const originalStorage = Object.getOwnPropertyDescriptor(
    globalThis,
    "localStorage",
  );
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: new MemoryStorage(),
  });
  try {
    const personId = "a".repeat(64);
    const window = browserWindowRecord();
    browserVisualPreferencesStorage.save(
      personId,
      instanceVisualOwnerRef("browser", window.contextRef),
      { windowOpacity: 0.55 },
    );
    const html = renderToStaticMarkup(
      <BrowserOpacityProjection personId={personId} window={window} />,
    );
    assert.match(html, /data-browser-opacity-percent="55"/);
  } finally {
    restoreLocalStorage(originalStorage);
  }
});

test("native browser surface subtracts an occluder into non-overlapping regions", () => {
  assert.deepEqual(
    subtractBrowserSurfaceOccluders(
      { left: 100, top: 50, width: 400, height: 300 },
      [{ left: 250, top: 100, width: 100, height: 100 }],
    ),
    [
      { left: 100, top: 50, width: 400, height: 50 },
      { left: 100, top: 100, width: 150, height: 100 },
      { left: 350, top: 100, width: 150, height: 100 },
      { left: 100, top: 200, width: 400, height: 150 },
    ],
  );
});

test("native regions are relative to full bounds and honor desktop UI scale", () => {
  assert.deepEqual(
    visibleBrowserSurfaceRegions(
      { left: 100, top: 50, width: 400, height: 300 },
      [{ left: 250, top: 100, width: 100, height: 100 }],
      2,
    ),
    [
      { x: 0, y: 0, width: 800, height: 100 },
      { x: 0, y: 100, width: 300, height: 200 },
      { x: 500, y: 100, width: 300, height: 200 },
      { x: 0, y: 300, width: 800, height: 300 },
    ],
  );
});

test("full occlusion keeps an empty region set instead of resizing the page", () => {
  assert.deepEqual(
    visibleBrowserSurfaceRegions(
      { left: 100, top: 80, width: 320, height: 220 },
      [{ left: 100, top: 80, width: 320, height: 220 }],
    ),
    [],
  );
  assert.deepEqual(
    visibleBrowserSurfaceRegions(
      { left: 100, top: 80, width: 320, height: 220 },
      [],
      1,
      true,
    ),
    [],
  );
});

test("browser focus state does not unmount, pause, or hide its runtime host", () => {
  const window = browserWindowRecord();
  const renderHost = (active: boolean) =>
    renderToStaticMarkup(
      <WindowContentHost
        window={window}
        auth={null as never}
        modeStatus={null as never}
        serverRuntimes={serverRuntimes}
        browserOpacityPercent={100}
        onActivitySelectionChange={() => {}}
        active={active}
      />,
    );

  const serverRuntimes = createAuthenticatedServerRuntimeBundle(
    "browser-window-test",
  );

  assert.equal(renderHost(false), renderHost(true));
  assert.doesNotMatch(renderHost(false), /data-browser-active/);
});

function BrowserOpacityProjection({
  personId,
  window,
}: Readonly<{ personId: string; window: DesktopWindowRecord }>) {
  const styles = useInstanceWindowStyles(personId, [window]);
  return (
    <output
      data-browser-opacity-percent={styles[window.id]?.opacityPercent ?? 100}
    />
  );
}

function browserWindowRecord(): DesktopWindowRecord {
  return {
    id: "browser-window-01",
    kind: "browser",
    contextRef: "browser-0000000000000001",
    browserUrl: "https://example.com/",
    title: "Example",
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
}

class MemoryStorage implements Storage {
  private readonly values = new Map<string, string>();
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

function restoreLocalStorage(descriptor: PropertyDescriptor | undefined) {
  if (descriptor === undefined) {
    Reflect.deleteProperty(globalThis, "localStorage");
  } else {
    Object.defineProperty(globalThis, "localStorage", descriptor);
  }
}
