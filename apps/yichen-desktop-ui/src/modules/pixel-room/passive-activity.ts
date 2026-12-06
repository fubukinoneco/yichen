import type { BeichenActivitySnapshot } from "../../../../../.tmp/yichen-contracts/index.js";
import { coarseBeichenActivity } from "../../platform/beichen-activity-store.js";
import type { PixelRoomActivityProjection } from "./contracts.js";

/** Fixed labels only: prompt text, tool names, arguments and results never enter presence. */
export function projectBeichenActivitySnapshot(
  snapshot: BeichenActivitySnapshot | null,
  userActive = false,
): PixelRoomActivityProjection {
  const activity = coarseBeichenActivity(snapshot);
  return {
    updatedAtUnixMs: snapshot?.updated_at_unix_ms ?? Date.now(),
    user: { state: userActive ? "active" : "idle", statusText: null },
    beichen: {
      state: activity?.phase ?? "idle",
      statusText: activity?.text ?? "休息中",
    },
  };
}
