import { X } from "lucide-react";

export type PendingWorkspace = Readonly<{ name: string; cancel: () => void }>;

export function WorkspaceConnectionStatus({
  connecting,
  pending,
}: Readonly<{ connecting: boolean; pending?: PendingWorkspace | null | undefined }>) {
  if (pending) {
    return (
      <div className="workspace-connection-pending">
        <span role="status" aria-live="polite">正在连接「{pending.name}」</span>
        <button className="icon-command" type="button" aria-label="取消切换" title="取消切换" onClick={pending.cancel}>
          <X size={15} aria-hidden="true" />
        </button>
      </div>
    );
  }
  return connecting ? (
    <p
      className="workspace-management-message"
      role="status"
      aria-live="polite"
    >
      正在连接工作区，请稍等
    </p>
  ) : null;
}
