import type { WindowViewport } from "../windows/window-state.js";

export const CONVERSATION_INSPECTOR_MIN_WIDTH = 256;
export const CONVERSATION_INSPECTOR_MAX_WIDTH = 720;
const WORKBENCH_PRESENTATION_VERSION = 1;
const storagePrefix = "yichen.workbench-presentation.v1.";

export type ConversationInspectorPresentation = Readonly<{
  open: boolean;
  width: number;
}>;

export const WORKBENCH_SESSION_PIN_LIMIT = 100;
export type WorkbenchSessionPin = Readonly<{ project_id: string; conversation_id: string; owner_epoch: number }>;
type WorkspacePins = Readonly<{ workspaceId: string; pins: readonly WorkbenchSessionPin[] }>;

type WorkbenchPresentation = Readonly<{
  hostWindow: WindowViewport | null;
  inspector: ConversationInspectorPresentation | null;
  sessionPins?: readonly WorkspacePins[];
}>;

const defaultPresentation: WorkbenchPresentation = {
  hostWindow: null,
  inspector: null,
};

function storageKey(personId: string): string {
  if (!/^[0-9a-f]{64}$/.test(personId)) throw new Error("invalid person identifier");
  return `${storagePrefix}${personId}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function boundedInteger(value: unknown, min: number, max: number): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= min && value <= max;
}

export function workbenchSessionPinKey(pin: WorkbenchSessionPin): string {
  return `${pin.project_id}/${pin.conversation_id}/${pin.owner_epoch}`;
}

function validWorkspaceId(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 256 && value.trim() === value;
}

function validPin(value: unknown): value is WorkbenchSessionPin {
  return isRecord(value) && typeof value.project_id === "string" && /^[0-9a-f]{32}$/.test(value.project_id) &&
    typeof value.conversation_id === "string" && /^[0-9a-f]{32}$/.test(value.conversation_id) &&
    boundedInteger(value.owner_epoch, 0, Number.MAX_SAFE_INTEGER);
}

type BranchPoint = Readonly<{ turn_id: string; turn_epoch: string; final_item_id: string }>;
export type WorkbenchBranchBookmark = Readonly<{ source: WorkbenchSessionPin; point: BranchPoint; child: WorkbenchSessionPin }>;
const branchLimit = 256;

function branchBookmark(value: unknown): WorkbenchBranchBookmark | null {
  if (!isRecord(value) || !validPin(value.source) || !validPin(value.child) ||
    value.source.conversation_id === value.child.conversation_id || !isRecord(value.point)) return null;
  const { turn_id, turn_epoch, final_item_id } = value.point;
  const id = (part: unknown): part is string => typeof part === "string" && /^[0-9a-f]{32}$/.test(part);
  if (!id(turn_id) || !id(turn_epoch) || !id(final_item_id)) return null;
  const ref = ({ project_id, conversation_id, owner_epoch }: WorkbenchSessionPin) => ({ project_id, conversation_id, owner_epoch });
  return { source: ref(value.source), child: ref(value.child), point: { turn_id, turn_epoch, final_item_id } };
}

// Local navigation receipts only. Titles, content and read access always come from the current directory.
export function workbenchBranchBookmarks(personId: string | null, workspaceId: string | null) {
  const key = personId !== null && /^[0-9a-f]{64}$/.test(personId) && validWorkspaceId(workspaceId)
    ? `${storageKey(personId)}.branches.${workspaceId}` : null;
  function read(): readonly WorkbenchBranchBookmark[] | null {
    try {
      if (key === null || !globalThis.localStorage) return null;
      const raw = globalThis.localStorage.getItem(key);
      if (raw === null) return [];
      if (raw.length > 256_000) return null;
      const values: unknown = JSON.parse(raw);
      if (!Array.isArray(values) || values.length > branchLimit) return null;
      const decoded: WorkbenchBranchBookmark[] = [];
      for (const value of values) {
        const bookmark = branchBookmark(value);
        if (!bookmark) return null;
        decoded.push(bookmark);
      }
      return decoded;
    } catch { return null; }
  }
  let links: readonly WorkbenchBranchBookmark[] = read() ?? [];
  const listeners = new Set<() => void>();
  const broadcast = () => { for (const listener of listeners) listener(); };
  function sync(event: StorageEvent) {
    if (key !== null && (event.key === key || event.key === null)) { links = read() ?? []; broadcast(); }
  }
  return {
    snapshot: () => links,
    subscribe(listener: () => void) {
      if (listeners.size === 0 && key !== null && typeof window !== "undefined") window.addEventListener("storage", sync);
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
        if (!listeners.size && key !== null && typeof window !== "undefined") window.removeEventListener("storage", sync);
      };
    },
    remember(value: WorkbenchBranchBookmark) {
      const link = branchBookmark(value);
      if (!link) return;
      const saved = read();
      const recent = new Map<string, WorkbenchBranchBookmark>();
      for (const row of [link, ...(saved ?? []), ...links]) {
        const id = workbenchSessionPinKey(row.child);
        if (!recent.has(id)) recent.set(id, row);
        if (recent.size >= branchLimit) break;
      }
      links = [...recent.values()];
      try { if (key !== null && saved !== null) globalThis.localStorage?.setItem(key, JSON.stringify(links)); } catch { /* Still usable in this window. */ }
      broadcast();
    },
  };
}

function decodePins(value: unknown): readonly WorkspacePins[] {
  if (!Array.isArray(value)) return [];
  const groups = new Map<string, WorkspacePins>();
  for (const group of value) {
    if (!isRecord(group) || !validWorkspaceId(group.workspaceId) || !Array.isArray(group.pins) || groups.has(group.workspaceId)) continue;
    const pins = new Map<string, WorkbenchSessionPin>();
    for (const pin of group.pins) {
      if (!validPin(pin)) continue;
      const key = workbenchSessionPinKey(pin);
      if (!pins.has(key)) pins.set(key, { project_id: pin.project_id, conversation_id: pin.conversation_id, owner_epoch: pin.owner_epoch });
      if (pins.size === WORKBENCH_SESSION_PIN_LIMIT) break;
    }
    if (pins.size) groups.set(group.workspaceId, { workspaceId: group.workspaceId, pins: [...pins.values()] });
  }
  return [...groups.values()];
}

function decodePresentation(raw: string | null): WorkbenchPresentation | null {
  if (raw === null) return defaultPresentation;
  const value: unknown = JSON.parse(raw);
  if (!isRecord(value) || value.version !== WORKBENCH_PRESENTATION_VERSION) return null;
  const { hostWindow, inspector } = value;
  const sessionPins = decodePins(value.sessionPins);
  return {
    hostWindow: isRecord(hostWindow) &&
      boundedInteger(hostWindow.width, 960, 16_384) && boundedInteger(hostWindow.height, 640, 16_384)
      ? { width: hostWindow.width, height: hostWindow.height }
      : null,
    inspector: isRecord(inspector) && typeof inspector.open === "boolean" &&
      boundedInteger(inspector.width, CONVERSATION_INSPECTOR_MIN_WIDTH, CONVERSATION_INSPECTOR_MAX_WIDTH)
      ? { open: inspector.open, width: inspector.width }
      : null,
    ...(sessionPins.length === 0 ? {} : { sessionPins }),
  };
}

export const workbenchPresentationStorage = {
  load(personId: string): WorkbenchPresentation {
    try {
      return decodePresentation(globalThis.localStorage?.getItem(storageKey(personId)) ?? null) ?? defaultPresentation;
    } catch {
      return defaultPresentation;
    }
  },

  save(personId: string, update: Partial<WorkbenchPresentation>): boolean {
    try {
      const storage = globalThis.localStorage;
      const key = storageKey(personId);
      if (storage === undefined) return false;
      const current = decodePresentation(storage.getItem(key));
      if (current === null) return false;
      storage.setItem(key, JSON.stringify({ version: WORKBENCH_PRESENTATION_VERSION, ...current, ...update }));
      return true;
    } catch {
      return false;
    }
  },

  loadSessionPins(personId: string, workspaceId: string): readonly WorkbenchSessionPin[] {
    return this.load(personId).sessionPins?.find((group) => group.workspaceId === workspaceId)?.pins ?? [];
  },

  setSessionPinned(personId: string, workspaceId: string, pin: WorkbenchSessionPin, pinned: boolean): readonly WorkbenchSessionPin[] | null {
    if (!validWorkspaceId(workspaceId) || !validPin(pin)) return null;
    const groups = this.load(personId).sessionPins ?? [];
    const before = groups.find((group) => group.workspaceId === workspaceId)?.pins ?? [];
    const key = workbenchSessionPinKey(pin);
    const rest = before.filter((entry) => workbenchSessionPinKey(entry) !== key);
    if (pinned === (rest.length !== before.length)) return before;
    if (pinned && rest.length >= WORKBENCH_SESSION_PIN_LIMIT) return null;
    const after = pinned ? [{ project_id: pin.project_id, conversation_id: pin.conversation_id, owner_epoch: pin.owner_epoch }, ...rest] : rest;
    const sessionPins = groups.filter((group) => group.workspaceId !== workspaceId);
    if (after.length) sessionPins.push({ workspaceId, pins: after });
    return this.save(personId, { sessionPins }) ? after : null;
  },
};
