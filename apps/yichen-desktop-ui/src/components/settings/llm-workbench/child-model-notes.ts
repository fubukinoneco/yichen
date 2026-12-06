import { useEffect, useRef, useState } from "react";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";
import { childModelNoteMaxChars, type ChildModelNotesRuntime, type ChildModelNotesSnapshot } from "../../../platform/workbench-child-model-notes.js";

export function useChildModelNotes(runtime: ChildModelNotesRuntime | undefined, visible: boolean, refresh: number) {
  const [snapshot, setSnapshot] = useState<ChildModelNotesSnapshot | null>(null);
  const [edits, setEdits] = useState<ReadonlyMap<string, string>>(new Map());
  const [enabledEdit, setEnabledEdit] = useState<boolean | null>(null);
  const [reading, setReading] = useState(false);
  const [saving, setSaving] = useState(false);
  const busy = reading || saving;
  const [message, setMessage] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const flight = useRef(false);
  const reloadRequired = useRef(false);
  const generation = useRef(0);
  const dirty = enabledEdit !== null || [...edits].some(([ref, text]) => text.trim() !== (snapshot?.notes[ref] ?? ""));
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const handledRetry = useRef(0);
  const reconcile = (next: ChildModelNotesSnapshot) => {
    setSnapshot(next);
    setEdits((old) => new Map([...old].filter(([key, value]) => (next.notes[key] ?? "") !== value.trim())));
    setEnabledEdit((old) => old === next.enabled ? null : old);
  };

  useEffect(() => {
    return () => { generation.current += 1; };
  }, []);

  useEffect(() => {
    const explicit = retry !== handledRetry.current;
    // Navigation must not silently rebase a draft onto an update from another window.
    if (runtime === undefined || !visible || flight.current || (!explicit && dirtyRef.current)) return;
    handledRetry.current = retry;
    let current = true;
    setReading(true);
    void runtime.read().then((next) => {
      if (!current || (!explicit && dirtyRef.current)) return;
      reconcile(next);
      reloadRequired.current = false;
      setMessage(null);
    }, () => {
      if (current) {
        reloadRequired.current = true;
        setMessage("暂不可读取模型备注，修改已保留。");
      }
    }).finally(() => { if (current) setReading(false); });
    return () => { current = false; setReading(false); };
  }, [runtime, visible, refresh, retry]);

  function edit(ref: string, text: string) {
    if (busy || snapshot === null || Array.from(text).length > childModelNoteMaxChars) return;
    setEdits((old) => {
      const next = new Map(old);
      if (text === (snapshot.notes[ref] ?? "")) next.delete(ref);
      else next.set(ref, text);
      return next;
    });
    if (!reloadRequired.current) setMessage(null);
  }

  async function save() {
    if (runtime === undefined || snapshot === null || !dirty || busy || flight.current || reloadRequired.current) return false;
    const resultGeneration = generation.current;
    const notes = new Map(Object.entries(snapshot.notes));
    for (const [ref, text] of edits) {
      if (text.trim()) notes.set(ref, text.trim());
      else notes.delete(ref);
    }
    flight.current = true;
    setSaving(true);
    try {
      const next = await runtime.save(snapshot.revision, Object.fromEntries(notes), enabledEdit ?? undefined);
      if (resultGeneration !== generation.current) return false;
      if (next.revision !== snapshot.revision + 1 || next.enabled !== (enabledEdit ?? snapshot.enabled) ||
          Object.keys(next.notes).length !== notes.size || [...notes].some(([ref, text]) => next.notes[ref] !== text)) {
        throw new Error("unconfirmed model notes");
      }
      reconcile(next);
      setMessage(null);
      return true;
    } catch (error) {
      if (resultGeneration !== generation.current) return false;
      reloadRequired.current = true;
      setMessage(error instanceof DesktopRuntimeError && error.code === "llm.workbench.child_model_notes.conflict"
        ? "模型备注已有新版，重新读取后再保存。" : "保存未确认，重新读取后再保存。修改已保留。");
      return false;
    } finally {
      flight.current = false;
      if (resultGeneration === generation.current) setSaving(false);
    }
  }

  return runtime === undefined ? undefined : {
    busy, saving, dirty, editable: snapshot !== null && !busy, canSave: snapshot !== null && !busy && !reloadRequired.current && dirty, message,
    enabling: enabledEdit === true, enabled: enabledEdit ?? snapshot?.enabled ?? false,
    toggle: (enabled: boolean) => {
      if (busy || snapshot === null) return;
      setEnabledEdit(enabled === snapshot.enabled ? null : enabled);
      if (!reloadRequired.current) setMessage(null);
    },
    value: (ref: string) => edits.get(ref) ?? snapshot?.notes[ref] ?? "", edit, save,
    discard: () => { setEdits(new Map()); setEnabledEdit(null); setMessage(null); }, reload: () => setRetry((current) => current + 1),
  };
}

export type ChildModelNotesEditor = NonNullable<ReturnType<typeof useChildModelNotes>>;
