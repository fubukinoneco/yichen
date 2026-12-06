export function WorkspaceConnectionStatus({
  connecting,
}: Readonly<{ connecting: boolean }>) {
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
