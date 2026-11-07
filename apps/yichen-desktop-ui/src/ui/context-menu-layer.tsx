import { useEffect } from "react";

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
}: Readonly<{
  state: ContextMenuState;
  onClose: () => void;
}>) {
  useEffect(() => {
    const close = () => onClose();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("blur", close);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [onClose]);

  return (
    <div
      className="system-context-menu"
      role="menu"
      aria-label={state.label}
      style={{ left: state.x, top: state.y }}
      onContextMenu={(event) => event.preventDefault()}
      onPointerDown={(event) => event.stopPropagation()}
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
