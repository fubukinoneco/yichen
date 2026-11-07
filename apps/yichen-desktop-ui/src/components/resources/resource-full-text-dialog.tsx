import { LoaderCircle, RotateCw, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { openReadonlyResourceText } from "./resource-notebook-open.js";
import "./resource-full-text-dialog.css";

export function ResourceFullTextDialog({
  title,
  value,
  sourceKey,
  sourceKind = "field",
  onOpened,
  onClose,
}: Readonly<{
  title: string;
  value: string;
  sourceKey: string;
  sourceKind?: "artifact" | "field";
  onOpened?: (sourceKey: string) => void;
  onClose: () => void;
}>) {
  const ref = useRef<HTMLDialogElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const openedRef = useRef(onOpened);
  openedRef.current = onOpened;
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const sourceToken = useMemo(() => ({ sourceKey, sourceKind, title, value, attempt }), [sourceKey, sourceKind, title, value, attempt]);
  const sourceRef = useRef(sourceToken);
  sourceRef.current = sourceToken;
  useEffect(() => {
    ref.current?.showModal();
  }, []);
  useEffect(() => {
    const { sourceKind, sourceKey, title, value } = sourceToken;
    let current = true;
    const isCurrent = () => current && sourceRef.current === sourceToken;
    setError(null);
    void openReadonlyResourceText({ kind: sourceKind, sourceKey, title, value }).then(
      () => {
        if (!isCurrent()) return;
        try {
          openedRef.current?.(sourceKey);
          closeRef.current();
        } catch {
          if (isCurrent()) setError("全文打开失败");
        }
      },
      () => { if (isCurrent()) setError("全文打开失败"); },
    );
    return () => { current = false; };
  }, [sourceToken]);
  return (
    <dialog
      ref={ref}
      className="resource-full-text"
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      aria-label={title}
    >
      <header>
        <strong>{title}</strong>
        <button type="button" title="关闭全文" onClick={onClose}>
          <X size={16} aria-hidden="true" />
        </button>
      </header>
      {error === null ? <p role="status"><LoaderCircle size={16} aria-hidden="true" />正在打开</p> : (
        <div>
          <p role="alert">{error}</p>
          <button type="button" title="重试" aria-label="重试" onClick={() => setAttempt((value) => value + 1)}>
            <RotateCw size={16} aria-hidden="true" />
          </button>
        </div>
      )}
    </dialog>
  );
}
