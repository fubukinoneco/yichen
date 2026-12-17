import { X } from "lucide-react";
import { type ReactNode, useId, useLayoutEffect, useRef } from "react";
import "./dialog.css";

export function ResourceWorkspaceDialog({
  title,
  testId,
  className,
  onDismiss,
  locked = false,
  showClose = true,
  children,
}: Readonly<{
  title: string;
  testId: string;
  className?: string;
  onDismiss: () => void;
  locked?: boolean;
  showClose?: boolean;
  children: ReactNode;
}>) {
  const titleId = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const node = dialog.current;
    if (node && !node.open) {
      node.showModal();
      node.querySelector<HTMLElement>("[data-dialog-initial-focus]")?.focus();
    }
    return () => node?.close();
  }, []);

  return (
    <dialog
      ref={dialog}
      className={
        className
          ? "resource-workspace-dialog " + className
          : "resource-workspace-dialog"
      }
      aria-labelledby={titleId}
      data-testid={testId}
      onCancel={(event) => {
        event.preventDefault();
        if (!locked) onDismiss();
      }}
    >
      <header className="resource-workspace-dialog__title">
        <h2 id={titleId}>{title}</h2>
        {showClose ? (
          <button
            type="button"
            aria-label="关闭"
            title="关闭"
            onClick={onDismiss}
            disabled={locked}
          >
            <X size={16} aria-hidden="true" />
          </button>
        ) : null}
      </header>
      <div className="resource-workspace-dialog__body">{children}</div>
    </dialog>
  );
}
