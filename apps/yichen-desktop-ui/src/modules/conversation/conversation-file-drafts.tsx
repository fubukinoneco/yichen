import { File, X } from "lucide-react";
import { conversationFileSize } from "../../ai/conversation-content.js";

export type ConversationDraftFile = Readonly<{ id: string; displayName: string; sizeBytes: number }>;

export function ConversationDraftFiles({ files, disabled, onRemove }: Readonly<{
  files: readonly ConversationDraftFile[];
  disabled: boolean;
  onRemove: (id: string) => void;
}>) {
  if (files.length === 0) return null;
  return (
    <div className="conversation-module__file-drafts">
      {files.map(({ id, displayName, sizeBytes }) => (
        <div key={id}>
          <File size={16} aria-hidden="true" />
          <span title={displayName}>{displayName}</span>
          <small>{conversationFileSize(sizeBytes)}</small>
          <button type="button" title={`移除${displayName}`} aria-label={`移除${displayName}`}
            disabled={disabled} onClick={() => onRemove(id)}><X size={14} aria-hidden="true" /></button>
        </div>
      ))}
    </div>
  );
}
