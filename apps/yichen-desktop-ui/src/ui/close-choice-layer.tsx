import { LoaderCircle, Minimize2, Power } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import type { DesktopCloseDecision } from "../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../design/effects.js";

export function CloseChoiceLayer({
  busy,
  error,
  onCancel,
  onDecide,
}: Readonly<{
  busy: boolean;
  error: string | null;
  onCancel: () => void;
  onDecide: (
    decision: DesktopCloseDecision,
    remember: boolean,
  ) => Promise<void>;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const cancelButton = useRef<HTMLButtonElement>(null);
  const [remember, setRemember] = useState(false);
  const [pendingDecision, setPendingDecision] =
    useState<DesktopCloseDecision | null>(null);
  const deciding = busy || pendingDecision !== null;

  async function decide(decision: DesktopCloseDecision) {
    if (deciding) return;
    setPendingDecision(decision);
    await nextPaint();
    try {
      await onDecide(decision, remember);
    } finally {
      setPendingDecision(null);
    }
  }

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (!element.open) element.showModal();
    cancelButton.current?.focus();
    return () => {
      if (element.open) element.close();
    };
  }, []);

  return (
    <dialog
      ref={dialog}
      className="close-choice-layer"
      {...effectAttributes("fade_in")}
      onCancel={(event) => {
        event.preventDefault();
        if (!deciding) onCancel();
      }}
    >
      <header className="close-choice-header">
        <h2>关闭易辰</h2>
      </header>
      <p>请选择关闭主窗口后的运行方式。</p>
      <div className="close-choice-options">
        <button
          type="button"
          disabled={deciding}
          onClick={() => void decide("background")}
          {...effectAttributes("press_feedback")}
        >
          {pendingDecision === "background" ? (
            <LoaderCircle
              className="close-choice-spinner"
              size={18}
              aria-hidden="true"
            />
          ) : (
            <Minimize2 size={18} aria-hidden="true" />
          )}
          <span>
            <strong>
              {pendingDecision === "background" ? "正在转入后台" : "关闭到后台"}
            </strong>
            <small>保留后台服务，可从系统托盘重新打开</small>
          </span>
        </button>
        <button
          type="button"
          disabled={deciding}
          onClick={() => void decide("exit")}
          {...effectAttributes("press_feedback")}
        >
          {pendingDecision === "exit" ? (
            <LoaderCircle
              className="close-choice-spinner"
              size={18}
              aria-hidden="true"
            />
          ) : (
            <Power size={18} aria-hidden="true" />
          )}
          <span>
            <strong>
              {pendingDecision === "exit" ? "正在准备退出" : "直接退出程序"}
            </strong>
            <small>停止易辰及其本地后台服务</small>
          </span>
        </button>
      </div>
      <label className="close-choice-remember">
        <input
          type="checkbox"
          checked={remember}
          disabled={deciding}
          onChange={(event) => setRemember(event.target.checked)}
        />
        <span>记住这次选择，下次不再询问</span>
      </label>
      {error === null ? null : (
        <p className="close-choice-error" role="alert">
          {error}
        </p>
      )}
      <footer className="close-choice-actions">
        <button
          ref={cancelButton}
          type="button"
          disabled={deciding}
          onClick={onCancel}
          {...effectAttributes("press_feedback")}
        >
          取消
        </button>
      </footer>
    </dialog>
  );
}

function nextPaint(): Promise<void> {
  return new Promise((resolve) =>
    window.requestAnimationFrame(() => resolve()),
  );
}
