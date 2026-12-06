import { RotateCw } from "lucide-react";
import { useEffect, useRef } from "react";

export function TerminalExitLayer({ busy, error, onRetry }: Readonly<{
  busy: boolean;
  error: string | null;
  onRetry: () => void | Promise<void>;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => { if (element?.open) element.close(); };
  }, []);

  return <dialog ref={dialog} className="confirmation-layer" aria-label="退出尚未完成"
    onCancel={(event) => event.preventDefault()}>
    <header className="confirmation-header"><h2>退出尚未完成</h2></header>
    <p>连接准入已关闭，易辰未恢复运行。请等当前操作结束后重新退出。</p>
    {error !== null && <p className="confirmation-error" role="alert">{error}</p>}
    {busy && <progress aria-label="正在重新准备退出" />}
    <footer className="confirmation-actions">
      <button type="button" data-confirm="true" disabled={busy} onClick={() => void onRetry()}>
        <RotateCw size={16} aria-hidden="true" />重新退出
      </button>
    </footer>
  </dialog>;
}
