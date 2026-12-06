import { X } from "lucide-react";
import type { ReactNode } from "react";
import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";

export function DetailDialog({
  title,
  children,
  onClose,
  suspended = false,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  suspended?: boolean | undefined;
}) {
  const container = useRef<HTMLDivElement>(null);
  const lastFocused = useRef<HTMLElement | null>(null);
  const close = useRef(onClose);
  close.current = onClose;
  function requestClose() {
    const active = document.activeElement;
    if (active instanceof HTMLElement && container.current?.contains(active))
      active.blur();
    close.current();
  }
  useEffect(() => {
    const previous =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    container.current?.focus();
    return () => {
      if (previous?.isConnected) previous.focus();
    };
  }, []);
  useEffect(() => {
    if (!suspended) {
      const target = lastFocused.current;
      if (target?.isConnected && container.current?.contains(target))
        target.focus();
      else container.current?.focus();
    }
  }, [suspended]);
  return createPortal(
    <div
      className="pixel-tools-detail-backdrop"
      onPointerDown={(event) => {
        if (!suspended && event.target === event.currentTarget) requestClose();
      }}
    >
      <div
        ref={container}
        className="pixel-tools-detail-dialog"
        role="dialog"
        aria-modal={!suspended}
        aria-hidden={suspended || undefined}
        aria-label={title}
        tabIndex={-1}
        onFocusCapture={(event) => {
          if (event.target instanceof HTMLElement)
            lastFocused.current = event.target;
        }}
        onKeyDown={(event) => {
          if (suspended || event.defaultPrevented) return;
          if (event.key === "Escape") {
            event.stopPropagation();
            event.preventDefault();
            requestClose();
          }
          if (event.key !== "Tab" || !container.current) return;
          const items = [
            ...container.current.querySelectorAll<HTMLElement>(
              'button:not(:disabled),input:not(:disabled):not([type="hidden"]),select:not(:disabled),textarea:not(:disabled),a[href]',
            ),
          ].filter((item) => item.getClientRects().length > 0);
          const first = items[0],
            last = items.at(-1);
          if (!first || !last) {
            event.preventDefault();
            container.current.focus();
            return;
          }
          if (
            event.shiftKey &&
            (document.activeElement === first ||
              document.activeElement === container.current)
          ) {
            event.preventDefault();
            last.focus();
          } else if (
            !event.shiftKey &&
            (document.activeElement === last ||
              document.activeElement === container.current)
          ) {
            event.preventDefault();
            first.focus();
          }
        }}
      >
        <header className="pixel-tools-detail-header">
          <h2>{title}</h2>
          <button
            type="button"
            className="pixel-tools-icon-button"
            title="关闭素材详情"
            aria-label="关闭素材详情"
            onClick={requestClose}
          >
            <X size={18} />
          </button>
        </header>
        <div className="pixel-tools-detail-scroll">{children}</div>
      </div>
    </div>,
    document.body,
  );
}
