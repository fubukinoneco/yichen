import { useState } from "react";
import { ArchiveRestore } from "lucide-react";
import type { NotebookCheckpoint } from "../../../../../.tmp/yichen-contracts/index.js";

export function OfficeRecoveryList({ drafts, disabled = false, onRecover }: {
  drafts: readonly NotebookCheckpoint[]; disabled?: boolean; onRecover(draftId: string): Promise<void>;
}) {
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  if (!drafts.length) return null;
  return <details className="notebook-office-recovery"><summary><ArchiveRestore size={16} />可恢复 Office 草稿（{drafts.length}）</summary>
    {drafts.map((draft) => <button type="button" key={draft.draft_id} disabled={disabled || busy} onClick={() => {
      setBusy(true); setError("");
      void onRecover(draft.draft_id).catch((cause: unknown) => setError(cause instanceof Error ? cause.message : String(cause))).finally(() => setBusy(false));
    }}>恢复 {String((draft.document as { title?: unknown }).title ?? draft.document_id)}</button>)}
    {error && <p role="alert">{error}</p>}
  </details>;
}
