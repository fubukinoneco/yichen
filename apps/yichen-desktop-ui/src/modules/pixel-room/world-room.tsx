import { WorldRoomCore, type WorldRoomCoreProps } from "./world-room-core.js";
import { desktopWorldRoomPresentationPorts } from "./world-scene-view.js";
import { useMemo } from "react";
import type { RoomSessionComposition } from "./use-room-session-core.js";

export type WorldRoomProps = Omit<WorldRoomCoreProps, "presentationPorts"> & Readonly<{
  sessionComposition?: RoomSessionComposition;
}>;

/** Existing Desktop callers retain their local default composition. */
export function WorldRoom(props: WorldRoomProps) {
  const presentationPorts = useMemo(() => props.sessionComposition === undefined ? desktopWorldRoomPresentationPorts
    : { ...desktopWorldRoomPresentationPorts, session: props.sessionComposition }, [props.sessionComposition]);
  return <WorldRoomCore {...props} presentationPorts={presentationPorts} />;
}
