import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const childModelNoteMaxChars = 240;
export type ChildModelNotesSnapshot = Readonly<{ revision: number; enabled: boolean; notes: Readonly<Record<string, string>> }>;
export type ChildModelNotesRuntime = Readonly<{
  read: () => Promise<ChildModelNotesSnapshot>;
  save: (expectedRevision: number, notes: Readonly<Record<string, string>>, enabled?: boolean) => Promise<ChildModelNotesSnapshot>;
}>;

function checkedNotes(value: unknown): ChildModelNotesSnapshot {
  const invalid = () => new DesktopRuntimeError("llm.workbench.child_model_notes.response_unconfirmed", "");
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw invalid();
  const { revision, notes, enabled = true } = value as Record<string, unknown>;
  if (typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 1 || typeof notes !== "object" || notes === null || Array.isArray(notes)) throw invalid();
  if (typeof enabled !== "boolean") throw invalid();
  const entries = Object.entries(notes);
  if (entries.length > 256 || entries.some(([ref, note]) => !ref.includes(":") || typeof note !== "string" ||
      !note || Array.from(note).length > childModelNoteMaxChars)) throw invalid();
  return { revision, enabled, notes: Object.fromEntries(entries) };
}

type Invoke = (name: string, operation: string, payload: object) => Promise<unknown>;

export function createChildModelNotesRuntime(invoke: Invoke): ChildModelNotesRuntime {
  const run = async (verb: "get" | "set", payload: object) => checkedNotes(await invoke(
    `llm_workbench_child_model_notes_${verb}`, `llm.management.child_model_notes.${verb}`, payload));
  return { read: () => run("get", {}), save: (expected_revision, notes, enabled) => run("set", {
    expected_revision, notes, ...(enabled === undefined ? {} : { enabled }),
  }) };
}

export const workbenchChildModelNotesRuntime = createChildModelNotesRuntime(invokeDesktopCommand);
