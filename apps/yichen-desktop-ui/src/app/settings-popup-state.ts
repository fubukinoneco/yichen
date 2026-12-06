import type { SettingsSection } from "./app-state.js";

export type SettingsPopupSize = Readonly<{ width: number; height: number }>;
type SettingsPopupPresentation = Readonly<{ section: SettingsSection; size: SettingsPopupSize | null }>;

export type SettingsPopupState = Readonly<{
  openSurface: string | null;
  presentations: ReadonlyMap<string, SettingsPopupPresentation>;
}>;

export type SettingsPopupAction =
  | Readonly<{ type: "open"; surface: string }>
  | Readonly<{ type: "close"; surface: string }>
  | Readonly<{ type: "select"; surface: string; section: SettingsSection }>
  | Readonly<{ type: "resize"; surface: string; size: SettingsPopupSize }>;

export const initialSettingsPopup: SettingsPopupState = { openSurface: null, presentations: new Map() };
const defaultPresentation: SettingsPopupPresentation = { section: "general", size: null };

export function settingsPopupSurface(workspaceId: string, desktopId: string | null): string {
  return desktopId === null
    ? JSON.stringify([workspaceId, "workbench"])
    : JSON.stringify([workspaceId, "desktop", desktopId]);
}

export function settingsPopupPresentation(state: SettingsPopupState, surface: string | null): SettingsPopupPresentation | null {
  if (surface === null || state.openSurface !== surface) return null;
  return state.presentations.get(surface) ?? defaultPresentation;
}

export function hideSettingsPopup(state: SettingsPopupState): SettingsPopupState {
  return state.openSurface === null ? state : { ...state, openSurface: null };
}

export function forgetSettingsPopup(state: SettingsPopupState, surface: string): SettingsPopupState {
  const closed = state.openSurface === surface ? hideSettingsPopup(state) : state;
  if (!closed.presentations.has(surface)) return closed;
  const presentations = new Map(closed.presentations);
  presentations.delete(surface);
  return { ...closed, presentations };
}

export function settingsPopupReducer(state: SettingsPopupState, action: SettingsPopupAction): SettingsPopupState {
  if (action.type === "open") return state.openSurface === action.surface ? state : { ...state, openSurface: action.surface };
  if (state.openSurface !== action.surface) return state;
  if (action.type === "close") return hideSettingsPopup(state);
  const current = state.presentations.get(action.surface) ?? defaultPresentation;
  if (action.type === "resize") {
    const { width, height } = action.size;
    if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0 ||
      current.size?.width === width && current.size.height === height) return state;
  } else if (current.section === action.section) return state;
  const presentations = new Map(state.presentations);
  presentations.set(action.surface, action.type === "select" ? { ...current, section: action.section } : { ...current, size: action.size });
  return { ...state, presentations };
}
