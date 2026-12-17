import { createContext, useContext, type KeyboardEvent, type MouseEvent } from "react";
import type { ContextMenuCommand } from "../../ui/context-menu-layer.js";

export type ExpressionMenuEvent = MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>;
export const ExpressionMenu = createContext<((event: ExpressionMenuEvent, extra: readonly ContextMenuCommand[]) => void) | null>(null);

// The child contributes only its local actions. One host owns the popup and focus.
export function useExpressionMenu(commands: readonly ContextMenuCommand[]) {
  const open = useContext(ExpressionMenu);
  return {
    onContextMenu: (event: MouseEvent<HTMLElement>) => open?.(event, commands),
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
      if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) open?.(event, commands);
    },
  };
}
