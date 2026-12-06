import { useEffect, useLayoutEffect, useRef } from "react";

import { effectAttributes } from "../design/effects.js";

export type ContextMenuCommand = Readonly<{
  commandId: string;
  label: string;
  disabled?: boolean;
  tone?: "default" | "danger";
  run: () => void;
}>;

export type ContextMenuState = Readonly<{
  x: number;
  y: number;
  label: string;
  commands: ReadonlyArray<ContextMenuCommand>;
}>;

export function ContextMenuLayer({
  state,
  onClose,
  keyboardAnchor,
}: Readonly<{
  state: ContextMenuState;
  onClose: () => void;
  keyboardAnchor?: HTMLElement;
}>) {
  const menu = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const element = menu.current;
    if (!keyboardAnchor || !element || typeof element.showPopover !== "function") return;
    element.showPopover();
    return () => { if (element.matches(":popover-open")) element.hidePopover(); };
  }, [keyboardAnchor]);
  useLayoutEffect(() => {
    const element = menu.current;
    if (!keyboardAnchor || !element) return;
    const rect = element.getBoundingClientRect();
    element.style.left = `${Math.max(6, Math.min(state.x, window.innerWidth - rect.width - 6))}px`;
    element.style.top = `${Math.max(6, Math.min(state.y, window.innerHeight - rect.height - 6))}px`;
    if (!element.contains(element.ownerDocument.activeElement)) {
      element.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({ preventScroll: true });
    }
  }, [keyboardAnchor, state]);
  useEffect(() => {
    const close = () => onClose();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        onClose();
        keyboardAnchor?.focus({ preventScroll: true });
      }
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("blur", close);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [keyboardAnchor, onClose]);

  return (
    <div
      className="system-context-menu"
      ref={menu}
      popover={keyboardAnchor === undefined ? undefined : "manual"}
      data-native-surface-overlay={keyboardAnchor === undefined ? undefined : "true"}
      role="menu"
      aria-label={state.label}
      style={{ left: state.x, top: state.y }}
      onContextMenu={(event) => event.preventDefault()}
      onPointerDown={(event) => event.stopPropagation()}
      onBlur={(event) => { if (keyboardAnchor && event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) onClose(); }}
      onKeyDown={(event) => {
        if (!keyboardAnchor || !["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
        const commands = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
        if (commands.length === 0) return;
        event.preventDefault();
        const current = commands.indexOf(event.target as HTMLButtonElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? commands.length - 1 :
          (current + (event.key === "ArrowDown" ? 1 : commands.length - 1)) % commands.length;
        commands[next]?.focus();
      }}
    >
      {state.commands.map((command) => (
        <button
          type="button"
          role="menuitem"
          key={command.commandId}
          disabled={command.disabled}
          data-tone={command.tone ?? "default"}
          onClick={() => {
            command.run();
            onClose();
          }}
          {...effectAttributes("press_feedback")}
        >
          {command.label}
        </button>
      ))}
    </div>
  );
}
