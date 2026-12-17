import { useEffect, useState, useSyncExternalStore } from "react";

import {
  failureCode,
  type IndexWorkspaceCommand,
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
  isWorkspaceRejection,
  requestIndexWorkspace,
} from "../../../platform/resource-index-workspace-runtime.js";

export type IndexField<N = string> = Readonly<{
  key: string;
  label: string;
  description: string;
  kind: "text" | "tags";
  count: N;
}>;

export const profileLimits = {
  databaseFields: 24,
  knowledgeFields: 16,
  count: 64,
  name: 160,
  description: 1024,
  guidance: 8192,
  knowledgePrompt: 32768,
  readMin: 1024,
  readMax: 32256,
  relatedMax: 8,
} as const;

const idPattern = /^[a-z][a-z0-9_]{0,63}$/;
export const invalid = () => new IndexWorkspaceError(invalidWorkspaceResponse);
const same = (left: unknown, right: unknown) =>
  JSON.stringify(left) === JSON.stringify(right);
export const labelText = (value: string) =>
  value.replace(/^[\s\u0085]+|[\s\u0085]+$/gu, "");

export function validProfileText(
  text: unknown,
  max: number,
  required = false,
): text is string {
  return (
    typeof text === "string" &&
    (!required || labelText(text) !== "") &&
    // biome-ignore lint/suspicious/noControlCharactersInRegex: Match the native profile control-character policy.
    !/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f\uD800-\uDFFF]/u.test(
      text,
    ) &&
    (text.length <= max / 4 || new TextEncoder().encode(text).length <= max)
  );
}

export function validProfileNumber(
  value: string,
  min: number,
  max: number,
  blank = false,
) {
  return (
    (blank && value === "") ||
    (/^[0-9]+$/.test(value) &&
      Number.isSafeInteger(Number(value)) &&
      Number(value) >= min &&
      Number(value) <= max)
  );
}

export function newProfileId(prefix: "method" | "field") {
  const bytes = window.crypto.getRandomValues(new Uint8Array(12));
  return `${prefix}_${Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
}

export const integer = (
  value: unknown,
  min: number,
  max: number,
): value is number =>
  typeof value === "number" &&
  Number.isSafeInteger(value) &&
  value >= min &&
  value <= max;
export const numberText = (value: number | null) =>
  value === null ? "" : String(value);
export const numberValue = (
  value: string,
  min: number,
  max: number,
  blank = false,
) =>
  validProfileNumber(value, min, max, blank)
    ? value === ""
      ? null
      : Number(value)
    : NaN;
export function decodeFields(
  value: unknown,
  max: number,
): readonly IndexField<number | null>[] {
  if (!Array.isArray(value) || value.length > max) throw invalid();
  const seen = new Set<string>();
  return value.map((field: unknown) => {
    if (!isRecord(field)) throw invalid();
    const { key, label, description, kind, count } = field;
    if (
      typeof key !== "string" ||
      !idPattern.test(key) ||
      seen.has(key) ||
      !validProfileText(label, profileLimits.name, true) ||
      !validProfileText(description, profileLimits.description) ||
      (kind !== "text" && kind !== "tags") ||
      (count !== null && !integer(count, 1, profileLimits.count))
    )
      throw invalid();
    seen.add(key);
    return { key, label: labelText(label), description, kind, count };
  });
}

export const toDraftField = (field: IndexField<number | null>): IndexField => ({
  ...field,
  count: numberText(field.count),
});
export const fromDraftField = (field: IndexField) => ({
  ...field,
  count: numberValue(field.count, 1, profileLimits.count, true),
});

export type ProfilePort<Stored, Draft> = Readonly<{
  load: IndexWorkspaceCommand;
  save: IndexWorkspaceCommand;
  decode: (value: unknown) => Stored;
  toDraft: (settings: Stored) => Draft;
  fromDraft: (settings: Draft) => Stored;
}>;

type ProfileState<Stored, Draft> = Readonly<{
  saved: Stored | null;
  draft: Draft | null;
  busy: "read" | "save" | null;
  pending: Stored | null;
  readError: string | null;
  saveError: string | null;
  notice: "saved" | "not_saved" | "changed" | null;
}>;

export function guardUnsavedProfile() {
  const prevent = (event: BeforeUnloadEvent) => {
    event.preventDefault();
    event.returnValue = true;
  };
  window.addEventListener("beforeunload", prevent);
  return () => window.removeEventListener("beforeunload", prevent);
}

function createProfileSession<Stored, Draft>(port: ProfilePort<Stored, Draft>) {
  let state: ProfileState<Stored, Draft> = {
    saved: null,
    draft: null,
    busy: null,
    pending: null,
    readError: null,
    saveError: null,
    notice: null,
  };
  const listeners = new Set<() => void>();

  function set(patch: Partial<ProfileState<Stored, Draft>>) {
    state = { ...state, ...patch };
    for (const listener of listeners) listener();
  }

  async function read() {
    if (state.busy !== null || (state.draft !== null && state.pending === null))
      return;
    const { saved: previous, pending } = state;
    set({ busy: "read", readError: null });
    try {
      const saved = port.decode(await requestIndexWorkspace(port.load));
      if (pending !== null && !same(saved, pending)) {
        set({
          saved,
          saveError: null,
          pending: null,
          notice: same(saved, previous) ? "not_saved" : "changed",
        });
      } else {
        set({
          saved,
          draft: null,
          pending: null,
          saveError: null,
          notice: pending === null ? null : "saved",
        });
      }
    } catch (error) {
      set({ readError: failureCode(error) });
    } finally {
      set({ busy: null });
    }
  }

  async function save() {
    if (
      state.saved === null ||
      state.busy !== null ||
      state.draft === null ||
      state.pending !== null ||
      state.readError !== null
    )
      return;
    let settings: Stored;
    try {
      settings = port.fromDraft(state.draft);
    } catch {
      return;
    }
    set({ busy: "save", saveError: null, notice: null });
    try {
      const saved = port.decode(
        await requestIndexWorkspace(port.save, { settings }),
      );
      if (!same(saved, settings)) throw invalid();
      set({ saved, draft: null, notice: "saved" });
    } catch (error) {
      const code = failureCode(error);
      const rejected = isWorkspaceRejection(code);
      set({ saveError: code, pending: rejected ? null : settings });
    } finally {
      set({ busy: null });
    }
  }

  return {
    snapshot: () => state,
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    read,
    save,
    change: (draft: Draft) => {
      if (
        state.saved === null ||
        state.busy !== null ||
        state.pending !== null ||
        state.readError !== null
      )
        return;
      set({
        draft: same(draft, port.toDraft(state.saved)) ? null : draft,
        saveError: null,
        notice: state.notice === "changed" ? "changed" : null,
      });
    },
    cancel: () => {
      if (state.busy === null && state.pending === null)
        set({ draft: null, saveError: null, notice: null });
    },
  };
}

export function useProfile<Stored, Draft>(
  port: ProfilePort<Stored, Draft>,
  active: boolean,
) {
  const [session] = useState(() => createProfileSession(port));
  const state = useSyncExternalStore(session.subscribe, session.snapshot);
  useEffect(() => {
    if (active && session.snapshot().pending === null) void session.read();
  }, [active, session]);
  const dirty = state.draft !== null;
  useEffect(() => (dirty ? guardUnsavedProfile() : undefined), [dirty]);
  let valid = true;
  if (state.draft !== null) {
    try {
      port.fromDraft(state.draft);
    } catch {
      valid = false;
    }
  }
  return {
    ...state,
    ...session,
    valid,
    dirty,
    value:
      state.draft ?? (state.saved === null ? null : port.toDraft(state.saved)),
  };
}

export function useSettingsDirtyNotification(
  dirty: boolean,
  notify?: (dirty: boolean) => void,
) {
  useEffect(() => {
    if (dirty && notify) {
      notify(true);
      return () => notify(false);
    }
  }, [dirty, notify]);
}
