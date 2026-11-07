import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";

import type { WindowViewport } from "../windows/window-state.js";

export function hasDesktopWindowRuntime(): boolean {
  return "__TAURI_INTERNALS__" in globalThis;
}

export type DesktopWindowLayout = Readonly<{
  editing: boolean;
  uiScale: number;
  hostWindowSize: WindowViewport;
}>;

type DesktopWindowLayoutPort = Readonly<{
  setLayoutEditing: (editing: boolean) => Promise<void>;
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
      // Editing observes host size rather than applying it to the native window.
      if (
        this.#applied !== null &&
        this.#applied.editing === layout.editing &&
        this.#applied.uiScale === layout.uiScale &&
        (layout.editing ||
          (this.#applied.hostWindowSize.width === layout.hostWindowSize.width &&
            this.#applied.hostWindowSize.height ===
              layout.hostWindowSize.height))
      )
        return true;
      this.#applied = null;
      await this.port.setLayoutEditing(layout.editing);
      if (!current()) return false;
      await this.port.setUiScale(layout.uiScale);
      if (!current()) return false;
      if (!layout.editing) {
        await this.port.restoreLogicalSize(layout.hostWindowSize);
      }
      if (!current()) return false;
      this.#applied = {
        ...layout,
        hostWindowSize: { ...layout.hostWindowSize },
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
  async setLayoutEditing(editing: boolean): Promise<void> {
    if (!hasDesktopWindowRuntime()) return;
    const currentWindow = getCurrentWindow();
    await Promise.all([
      currentWindow.setResizable(editing),
      currentWindow.setMaximizable(editing),
    ]);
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

  async setUiScale(scale: number): Promise<void> {
    if (!hasDesktopWindowRuntime()) return;
    await getCurrentWebview().setZoom(scale);
  },

  async listenLogicalResize(
    listener: (size: WindowViewport) => void,
  ): Promise<() => void> {
    if (!hasDesktopWindowRuntime()) {
      const onResize = () =>
        listener({ width: window.innerWidth, height: window.innerHeight });
      window.addEventListener("resize", onResize);
      return () => window.removeEventListener("resize", onResize);
    }
    const currentWindow = getCurrentWindow();
    let scaleFactor = await currentWindow.scaleFactor();
    const stopScale = await currentWindow.onScaleChanged(({ payload }) => {
      scaleFactor = payload.scaleFactor;
      const size = payload.size.toLogical(scaleFactor);
      listener({ width: size.width, height: size.height });
    });
    try {
      const stopResize = await currentWindow.onResized(({ payload }) => {
        const size = payload.toLogical(scaleFactor);
        listener({ width: size.width, height: size.height });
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
