import { invoke, isTauri } from "@tauri-apps/api/core";
import {
  availableMonitors,
  currentMonitor,
  getCurrentWindow,
} from "@tauri-apps/api/window";
import type {
  DesktopPetPoint,
  DesktopPetVisibleWindow,
  DesktopPetWindowEnvironment,
  DesktopPetWorkArea,
} from "../modules/ai-avatar/desktop-pet-engine.js";
import type { DesktopPetWindowPort } from "../modules/ai-avatar/desktop-pet-runtime.js";
import {
  type Live2dSurfaceRuntimeIdentity,
  startLive2dWindowDrag,
} from "./live2d-runtime.js";

const MAX_DESKTOP_COORDINATE = 1_000_000;
const VISIBLE_WINDOW_REFRESH_MS = 2_000;
const MAX_VISIBLE_WINDOWS = 24;
const WORK_AREA_REFRESH_MS = 10_000;
const MAX_WORK_AREAS = 16;

function validCoordinate(value: number): boolean {
  return (
    Number.isFinite(value) &&
    value >= -MAX_DESKTOP_COORDINATE &&
    value <= MAX_DESKTOP_COORDINATE
  );
}

export function normalizeDesktopPetVisibleWindows(
  value: unknown,
): readonly DesktopPetVisibleWindow[] {
  if (!Array.isArray(value)) return [];
  const windows: DesktopPetVisibleWindow[] = [];
  for (const candidate of value.slice(0, MAX_VISIBLE_WINDOWS)) {
    if (
      typeof candidate !== "object" ||
      candidate === null ||
      Array.isArray(candidate)
    ) {
      continue;
    }
    const record = candidate as Record<string, unknown>;
    const { x, y, width, height } = record;
    if (
      typeof x !== "number" ||
      typeof y !== "number" ||
      typeof width !== "number" ||
      typeof height !== "number" ||
      !validCoordinate(x) ||
      !validCoordinate(y) ||
      !Number.isSafeInteger(width) ||
      !Number.isSafeInteger(height) ||
      width < 96 ||
      height < 64 ||
      width > MAX_DESKTOP_COORDINATE ||
      height > MAX_DESKTOP_COORDINATE
    ) {
      continue;
    }
    windows.push({ x, y, width, height });
  }
  return windows;
}

export function normalizeDesktopPetWorkAreas(
  value: unknown,
): readonly DesktopPetWorkArea[] {
  if (!Array.isArray(value)) return [];
  const areas: DesktopPetWorkArea[] = [];
  const seen = new Set<string>();
  for (const candidate of value.slice(0, MAX_WORK_AREAS)) {
    if (
      typeof candidate !== "object" ||
      candidate === null ||
      Array.isArray(candidate)
    ) {
      continue;
    }
    const { x, y, width, height } = candidate as Record<string, unknown>;
    if (
      typeof x !== "number" ||
      typeof y !== "number" ||
      typeof width !== "number" ||
      typeof height !== "number" ||
      !validCoordinate(x) ||
      !validCoordinate(y) ||
      !Number.isSafeInteger(width) ||
      !Number.isSafeInteger(height) ||
      width <= 0 ||
      height <= 0 ||
      width > MAX_DESKTOP_COORDINATE ||
      height > MAX_DESKTOP_COORDINATE
    ) {
      continue;
    }
    const key = `${x}:${y}:${width}:${height}`;
    if (seen.has(key)) continue;
    seen.add(key);
    areas.push({ x, y, width, height });
  }
  return areas;
}

function selectCurrentWorkArea(
  position: DesktopPetPoint,
  size: Readonly<{ width: number; height: number }>,
  workAreas: readonly DesktopPetWorkArea[],
): DesktopPetWorkArea | null {
  const centerX = position.x + size.width / 2;
  const centerY = position.y + size.height / 2;
  return (
    workAreas.find(
      (area) =>
        centerX >= area.x &&
        centerX < area.x + area.width &&
        centerY >= area.y &&
        centerY < area.y + area.height,
    ) ??
    workAreas[0] ??
    null
  );
}

function browserEnvironment(): DesktopPetWindowEnvironment {
  const screen = window.screen as Screen & {
    availLeft?: number;
    availTop?: number;
  };
  const workArea = {
    x: Math.round(screen.availLeft ?? 0),
    y: Math.round(screen.availTop ?? 0),
    width: Math.max(1, Math.round(screen.availWidth)),
    height: Math.max(1, Math.round(screen.availHeight)),
  };
  return {
    position: {
      x: Math.round(window.screenX),
      y: Math.round(window.screenY),
    },
    size: {
      width: Math.max(1, Math.round(window.outerWidth || window.innerWidth)),
      height: Math.max(1, Math.round(window.outerHeight || window.innerHeight)),
    },
    workArea,
    workAreas: [workArea],
  };
}

export function createDesktopPetWindowPort(
  identity: Live2dSurfaceRuntimeIdentity,
): DesktopPetWindowPort {
  if (!isTauri()) {
    return {
      captureEnvironment: async () => browserEnvironment(),
      moveTo: async () => {
        throw new Error("desktop_pet.native_window_unavailable");
      },
      startNativeDrag: async () => {
        throw new Error("desktop_pet.native_window_unavailable");
      },
    };
  }

  const currentWindow = getCurrentWindow();
  let visibleWindows: readonly DesktopPetVisibleWindow[] = [];
  let visibleWindowsRefreshAt = 0;
  let visibleWindowsPending: Promise<
    readonly DesktopPetVisibleWindow[]
  > | null = null;
  let workAreas: readonly DesktopPetWorkArea[] = [];
  let workAreasRefreshAt = 0;
  let workAreasPending: Promise<readonly DesktopPetWorkArea[]> | null = null;
  const captureVisibleWindows = (): Promise<
    readonly DesktopPetVisibleWindow[]
  > => {
    const now = Date.now();
    if (now < visibleWindowsRefreshAt) return Promise.resolve(visibleWindows);
    if (visibleWindowsPending !== null) return visibleWindowsPending;
    visibleWindowsRefreshAt = now + VISIBLE_WINDOW_REFRESH_MS;
    visibleWindowsPending = invoke<unknown>("live2d_visible_window_rects")
      .then(normalizeDesktopPetVisibleWindows)
      .catch(() => [])
      .then((value) => {
        visibleWindows = value;
        return value;
      })
      .finally(() => {
        visibleWindowsPending = null;
      });
    return visibleWindowsPending;
  };
  const captureWorkAreas = (): Promise<readonly DesktopPetWorkArea[]> => {
    const now = Date.now();
    if (now < workAreasRefreshAt && workAreas.length > 0) {
      return Promise.resolve(workAreas);
    }
    if (workAreasPending !== null) return workAreasPending;
    workAreasRefreshAt = now + WORK_AREA_REFRESH_MS;
    workAreasPending = availableMonitors()
      .then((monitors) =>
        normalizeDesktopPetWorkAreas(
          monitors.map((monitor) => ({
            x: monitor.workArea.position.x,
            y: monitor.workArea.position.y,
            width: monitor.workArea.size.width,
            height: monitor.workArea.size.height,
          })),
        ),
      )
      .catch(async () => {
        const monitor = await currentMonitor();
        return monitor === null
          ? []
          : normalizeDesktopPetWorkAreas([
              {
                x: monitor.workArea.position.x,
                y: monitor.workArea.position.y,
                width: monitor.workArea.size.width,
                height: monitor.workArea.size.height,
              },
            ]);
      })
      .then((value) => {
        workAreas = value;
        return value;
      })
      .finally(() => {
        workAreasPending = null;
      });
    return workAreasPending;
  };
  return {
    captureEnvironment: async () => {
      const [position, size, areas, windows] = await Promise.all([
        currentWindow.outerPosition(),
        currentWindow.outerSize(),
        captureWorkAreas(),
        captureVisibleWindows(),
      ]);
      const normalizedPosition = { x: position.x, y: position.y };
      const normalizedSize = { width: size.width, height: size.height };
      const workArea = selectCurrentWorkArea(
        normalizedPosition,
        normalizedSize,
        areas,
      );
      if (workArea === null) {
        throw new Error("desktop_pet.monitor_unavailable");
      }
      return {
        position: normalizedPosition,
        size: normalizedSize,
        workArea,
        workAreas: areas,
        visibleWindows: windows,
      };
    },
    moveTo: async (position: DesktopPetPoint) => {
      if (!validCoordinate(position.x) || !validCoordinate(position.y)) {
        throw new Error("desktop_pet.window_position_invalid");
      }
      await invoke("live2d_window_set_position", {
        sessionOwner: identity.sessionOwner,
        runtimeGeneration: identity.generation,
        x: Math.round(position.x),
        y: Math.round(position.y),
      });
    },
    capturePosition: async () => {
      const position = await currentWindow.outerPosition();
      return { x: position.x, y: position.y };
    },
    startNativeDrag: () => startLive2dWindowDrag(identity),
  };
}
