import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Check, X } from "lucide-react";
import type { EditableObjectField } from "../document-core/object-fields.js";
import "./object-field-editor.css";
import {
  useDocumentEditorComposition,
  type DocumentEditorInteractionState,
} from "./interaction-state.js";

export interface ObjectFieldSession {
  docId: string;
  flowId: string;
  nodeId?: string;
  objectId: string;
  fingerprint: string;
  field: EditableObjectField;
  rect: { left: number; top: number; width: number; height: number };
}

export interface ObjectFieldEditorDraft {
  objectId: string;
  fingerprint: string;
  value: string;
  selectionStart: number;
  selectionEnd: number;
  error: string;
  pending: Promise<void> | null;
}

export function ObjectFieldEditor({
  session,
  onSave,
  onCancel,
  initialDraft,
  onDraftChange,
  interactionState,
}: {
  session: ObjectFieldSession;
  onSave: (text: string) => Promise<void>;
  onCancel: () => void;
  initialDraft?: ObjectFieldEditorDraft;
  onDraftChange?: (draft: ObjectFieldEditorDraft) => void;
  interactionState?: DocumentEditorInteractionState;
}) {
  const compositionHandlers = useDocumentEditorComposition(interactionState);
  const saved =
    initialDraft?.objectId === session.objectId &&
    initialDraft.fingerprint === session.fingerprint
      ? initialDraft
      : undefined;
  const [value, setValue] = useState(saved?.value ?? session.field.text),
    [busy, setBusy] = useState(Boolean(saved?.pending)),
    [error, setError] = useState(saved?.error || "");
  const [selection, setSelection] = useState(() => ({
    start: saved?.selectionStart ?? 0,
    end: saved?.selectionEnd ?? session.field.text.length,
  }));
  const restoredSelection = useRef(selection);
  const pending = useRef<Promise<void> | null>(saved?.pending || null);
  const draftListener = useRef(onDraftChange);
  draftListener.current = onDraftChange;
  const input = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    input.current?.focus();
    input.current?.setSelectionRange(
      restoredSelection.current.start,
      restoredSelection.current.end,
    );
  }, []);
  useEffect(() => {
    const operation = pending.current;
    if (!operation) return;
    let mounted = true;
    void operation
      .catch((reason) => {
        if (mounted)
          setError(reason instanceof Error ? reason.message : String(reason));
      })
      .finally(() => {
        if (mounted) {
          pending.current = null;
          setBusy(false);
        }
      });
    return () => {
      mounted = false;
    };
  }, []);
  useLayoutEffect(() => {
    draftListener.current?.({
      objectId: session.objectId,
      fingerprint: session.fingerprint,
      value,
      selectionStart: selection.start,
      selectionEnd: selection.end,
      error,
      pending: busy ? pending.current : null,
    });
  }, [value, selection, error, busy, session.objectId, session.fingerprint]);
  const width = Math.min(
    Math.max(230, session.rect.width),
    window.innerWidth - 24,
  );
  const left = Math.max(
    12,
    Math.min(session.rect.left, window.innerWidth - width - 12),
  );
  const top = Math.max(
    12,
    Math.min(session.rect.top, window.innerHeight - 210),
  );
  const save = async () => {
    if (busy || pending.current) return;
    setBusy(true);
    setError("");
    try {
      const operation = Promise.resolve().then(() => onSave(value));
      pending.current = operation;
      await operation;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      pending.current = null;
      setBusy(false);
    }
  };
  return (
    <section
      className="object-field-editor"
      role="dialog"
      aria-label={`编辑输入框：${session.field.label}`}
      style={{ left, top, width }}
      {...compositionHandlers}
    >
      <header>
        <strong>{session.field.label}</strong>
        <button
          type="button"
          aria-label="取消编辑输入框"
          title="取消"
          disabled={busy}
          onClick={onCancel}
        >
          <X size={15} />
        </button>
      </header>
      <textarea
        ref={input}
        aria-label="对象输入框内容"
        value={value}
        rows={3}
        disabled={busy}
        maxLength={20000}
        onSelect={(event) =>
          setSelection({
            start: event.currentTarget.selectionStart,
            end: event.currentTarget.selectionEnd,
          })
        }
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            onCancel();
          }
          if (
            e.key === "Enter" &&
            (e.ctrlKey || e.metaKey) &&
            !e.nativeEvent.isComposing
          ) {
            e.preventDefault();
            void save();
          }
        }}
      />
      {error && <p role="alert">{error}</p>}
      <footer>
        <button
          type="button"
          className="field-save"
          disabled={busy}
          onClick={() => void save()}
        >
          <Check size={15} />
          {busy ? "保存中" : "保存文字"}
        </button>
      </footer>
    </section>
  );
}
