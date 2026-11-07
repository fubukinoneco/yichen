import { RotateCw, X } from "lucide-react";
import { type ReactNode, useEffect, useRef } from "react";
import { FullPageTerminal } from "../components/terminal/read-only-terminal.js";
import { effectAttributes } from "../design/effects.js";
import { isInstanceOwnedVisualRef } from "../design/instance-visual-preferences.js";
import { useInstanceSubpageStyle } from "../design/instance-visual-style.js";

export function shouldCloseFullPageOnEscape(event: Pick<KeyboardEvent, "key" | "defaultPrevented" | "isComposing" | "keyCode">, innerModalOpen = false): boolean {
  return event.key === "Escape" && !event.defaultPrevented && !event.isComposing && event.keyCode !== 229 && !innerModalOpen;
}

export function FullPageLayer({
  title,
  children,
  onClose,
  onRefresh,
  headerless = false,
  visualOwner = null,
  showTerminal = true,
}: Readonly<{
  title: string;
  children: ReactNode;
  onClose: () => void;
  onRefresh?: (() => void) | undefined;
  headerless?: boolean | undefined;
  visualOwner?: Readonly<{ personId: string; ownerRef: string }> | null;
  showTerminal?: boolean | undefined;
}>) {
  const closeButton = useRef<HTMLButtonElement>(null);
  const layerRoot = useRef<HTMLElement>(null);
  const latestOnClose = useRef(onClose);
  latestOnClose.current = onClose;
  const instanceVisualOwner =
    visualOwner !== null && isInstanceOwnedVisualRef(visualOwner.ownerRef)
      ? visualOwner
      : null;
  const visualStyle = useInstanceSubpageStyle(
    instanceVisualOwner?.personId ?? null,
    instanceVisualOwner?.ownerRef ?? null,
  );

  useEffect(() => {
    closeButton.current?.focus();
    const closeOnEscape = (event: KeyboardEvent) => {
      const innerModalOpen = layerRoot.current?.querySelector("dialog[open], [role='dialog'][aria-modal='true']") != null;
      if (shouldCloseFullPageOnEscape(event, innerModalOpen)) {
        event.preventDefault();
        latestOnClose.current();
      }
    };
    window.addEventListener("keydown", closeOnEscape);
    return () => window.removeEventListener("keydown", closeOnEscape);
  }, []);

  return (
    <div className="full-page-backdrop">
      <section
        ref={layerRoot}
        className="full-page-layer"
        style={visualStyle}
        data-visual-scope={instanceVisualOwner === null ? "system" : "instance"}
        data-headerless={headerless}
        role="dialog"
        aria-modal="true"
        aria-label={headerless ? title : undefined}
        aria-labelledby={headerless ? undefined : "full-page-title"}
        {...effectAttributes("fade_in")}
      >
        {headerless ? null : (
          <header className="full-page-header">
            <h1 id="full-page-title">{title}</h1>
            <div className="full-page-controls">
              {onRefresh === undefined ? null : (
                <button
                  type="button"
                  aria-label={`刷新${title}`}
                  title={`刷新${title}`}
                  onClick={onRefresh}
                  {...effectAttributes("press_feedback")}
                >
                  <RotateCw size={16} aria-hidden="true" />
                </button>
              )}
              <button
                ref={closeButton}
                type="button"
                aria-label={`关闭${title}`}
                title={`关闭${title}`}
                onClick={onClose}
                {...effectAttributes("press_feedback")}
              >
                <X size={18} aria-hidden="true" />
              </button>
            </div>
          </header>
        )}
        <div className="full-page-content">{children}</div>
        {showTerminal ? <FullPageTerminal /> : null}
      </section>
    </div>
  );
}
