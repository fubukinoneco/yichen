import { X } from "lucide-react";
import { useId, useLayoutEffect, useRef, type ReactNode } from "react";

export function ResourceContentModal({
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
    node?.showModal();
    return () => node?.close();
  }, []);

  return (
    <dialog
      ref={dialog}
      className={
        className
          ? "resource-content-dialog resource-table-page " + className
          : "resource-content-dialog resource-table-page"
      }
      aria-labelledby={titleId}
      data-testid={testId}
      onCancel={(event) => {
        event.preventDefault();
        if (!locked) onDismiss();
      }}
    >
      <header className="resource-content-dialog__title">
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
      <div className="resource-content-dialog__body">{children}</div>
    </dialog>
  );
}
