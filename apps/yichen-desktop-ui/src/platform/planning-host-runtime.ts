import { listen } from "@tauri-apps/api/event";
import type { PlanningChanged } from "../../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningRuntime,
  type PlanningRuntimePort,
} from "../modules/planning/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export function createPlanningHostRuntime(
  scopeKey: string,
  workspaceId: string,
): PlanningRuntimePort {
  return createPlanningRuntime({
    scopeKey,
    preferenceScope: workspaceId,
    invoke: invokeDesktopCommand,
    subscribeChanged(listener) {
      let active = true;
      let stop: (() => void) | undefined;
      void listen<PlanningChanged>("planning:changed", ({ payload }) => {
        if (
          active &&
          payload.workspace_id === workspaceId &&
          Number.isSafeInteger(payload.change_cursor) &&
          payload.change_cursor > 0
        ) {
          listener({ scopeKey, changeCursor: payload.change_cursor });
        }
      })
        .then((unlisten) => {
          if (active) stop = unlisten;
          else unlisten();
        })
        .catch(() => {
          // View-focus refresh remains available when the optional wake is absent.
        });
      return () => {
        active = false;
        stop?.();
      };
    },
  });
}
