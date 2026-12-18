import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";

import type { WindowViewport } from "../windows/window-state.js";

export function hasDesktopWindowRuntime(): boolean {
  return "__TAURI_INTERNALS__" in globalThis;
}

export type DesktopWindowLayout = Readonly<{
  surfaceKey: string;
  resizable: boolean;
  uiScale: number;
  restoreSize: WindowViewport | null;
}>;

export type LogicalWindowSize = Readonly<{
  size: WindowViewport;
  scaleFactor: number;
}>;

export type LogicalWindowResize = LogicalWindowSize & Readonly<{
  source: "resize" | "scale";
}>;

type DesktopWindowLayoutPort = Readonly<{
  setResizable: (resizable: boolean) => Promise<void>;
  setUiScale: (scale: number) => Promise<void>;
  restoreLogicalSize: (size: WindowViewport) => Promise<void>;
}>;

export class DesktopWindowLayoutCoordinator {
  #sequence = 0;
  #pending = Promise.resolve();
  #applied: DesktopWindowLayout | null = null;

  constructor(readonly port: DesktopWindowLayoutPort) {}

  apply(
    layout: DesktopWindowLayout,
    isCurrent: () => boolean,
  ): Promise<boolean> {
    const sequence = ++this.#sequence;
    const current = () => sequence === this.#sequence && isCurrent();
    const operation = this.#pending.then(async () => {
      if (!current()) return false;
      if (
        this.#applied !== null &&
        this.#applied.surfaceKey === layout.surfaceKey &&
        this.#applied.resizable === layout.resizable &&
        this.#applied.uiScale === layout.uiScale &&
        this.#applied.restoreSize?.width === layout.restoreSize?.width &&
        this.#applied.restoreSize?.height === layout.restoreSize?.height
      )
        return true;
      this.#applied = null;
      await this.port.setResizable(layout.resizable);
      if (!current()) return false;
      await this.port.setUiScale(layout.uiScale);
      if (!current()) return false;
      if (layout.restoreSize !== null) {
        await this.port.restoreLogicalSize(layout.restoreSize);
      }
      if (!current()) return false;
      this.#applied = {
        ...layout,
        restoreSize: layout.restoreSize === null ? null : { ...layout.restoreSize },
      };
      return true;
    });
    // An issued native resize cannot be cancelled. Serialize the latest surface
    // behind it so a late old resize cannot become the final native state.
    this.#pending = operation.then(
      () => undefined,
      () => undefined,
    );
    return operation;
  }
}

export const desktopWindowRuntime = {
  applyLayout(
    layout: DesktopWindowLayout,
    isCurrent: () => boolean,
  ): Promise<boolean> {
    return layoutCoordinator.apply(layout, isCurrent);
  },
  async setResizable(resizable: boolean): Promise<void> {
    if (!hasDesktopWindowRuntime()) return;
    const currentWindow = getCurrentWindow();
    await Promise.all([
      currentWindow.setResizable(resizable),
      currentWindow.setMaximizable(resizable),
    ]);
  },

  async isMaximized(): Promise<boolean> {
    return hasDesktopWindowRuntime() && getCurrentWindow().isMaximized();
  },

  async restoreLogicalSize(size: WindowViewport): Promise<void> {
    if (!hasDesktopWindowRuntime()) return;
    const currentWindow = getCurrentWindow();
    if (await currentWindow.isMaximized()) await currentWindow.unmaximize();
    await currentWindow.setSize(new LogicalSize(size.width, size.height));
  },

  async logicalSize(): Promise<WindowViewport | null> {
    if (!hasDesktopWindowRuntime()) {
      return { width: window.innerWidth, height: window.innerHeight };
    }
    const currentWindow = getCurrentWindow();
    const [size, scaleFactor] = await Promise.all([
      currentWindow.innerSize(),
      currentWindow.scaleFactor(),
    ]);
    const logical = size.toLogical(scaleFactor);
    return { width: logical.width, height: logical.height };
  },

  async normalLogicalSize(): Promise<LogicalWindowSize | null> {
    if (!hasDesktopWindowRuntime()) {
      return { size: { width: window.innerWidth, height: window.innerHeight }, scaleFactor: 1 };
    }
    const currentWindow = getCurrentWindow();
    const [innerSize, scaleFactor, minimized, maximized, fullscreen] = await Promise.all([
      currentWindow.innerSize(), currentWindow.scaleFactor(), currentWindow.isMinimized(),
      currentWindow.isMaximized(), currentWindow.isFullscreen(),
    ]);
    if (minimized || maximized || fullscreen || innerSize.width === 0 || innerSize.height === 0) return null;
    const { width, height } = innerSize.toLogical(scaleFactor);
    return { size: { width, height }, scaleFactor };
  },

  async setUiScale(scale: number): Promise<void> {
    if (!hasDesktopWindowRuntime()) return;
    await getCurrentWebview().setZoom(scale);
  },

  async listenLogicalResize(
    listener: (event: LogicalWindowResize) => void,
  ): Promise<() => void> {
    if (!hasDesktopWindowRuntime()) {
      const onResize = () =>
        listener({ size: { width: window.innerWidth, height: window.innerHeight }, scaleFactor: 1, source: "resize" });
      window.addEventListener("resize", onResize);
      return () => window.removeEventListener("resize", onResize);
    }
    const currentWindow = getCurrentWindow();
    let scaleFactor = await currentWindow.scaleFactor();
    let dpiSize: WindowViewport | null = null;
    const stopScale = await currentWindow.onScaleChanged(({ payload }) => {
      scaleFactor = payload.scaleFactor;
      dpiSize = { width: payload.size.width, height: payload.size.height };
      const { width, height } = payload.size.toLogical(scaleFactor);
      listener({ size: { width, height }, scaleFactor, source: "scale" });
    });
    try {
      const stopResize = await currentWindow.onResized(({ payload }) => {
        // Windows also emits a resize for the physical size suggested by a DPI transition.
        const source = dpiSize?.width === payload.width && dpiSize.height === payload.height ? "scale" : "resize";
        dpiSize = null;
        const { width, height } = payload.toLogical(scaleFactor);
        listener({ size: { width, height }, scaleFactor, source });
      });
      return () => {
        stopResize();
        stopScale();
      };
    } catch (error) {
      stopScale();
      throw error;
    }
  },
};

const layoutCoordinator = new DesktopWindowLayoutCoordinator(
  desktopWindowRuntime,
);
