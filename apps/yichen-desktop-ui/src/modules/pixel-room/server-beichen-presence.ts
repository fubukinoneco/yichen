import type { BeichenActivityStore } from "../../platform/beichen-activity-store.js";
import type { ServerWorldPresenceInput } from "../../platform/server-pixel-room-world-runtime.js";
import { projectBeichenActivitySnapshot } from "./passive-activity.js";
import type { WorldRoomPresenceUpdate } from "./world-ports.js";
import { WorldRoomSession, type WorldSessionClock } from "./world-session.js";

type OwnBeichenPresenceOptions = Readonly<{
  store: Pick<BeichenActivityStore, "snapshot" | "subscribe">;
  position: () => Pick<WorldRoomPresenceUpdate, "mapId" | "position">;
  publish: (
    presence: ServerWorldPresenceInput,
    signal: AbortSignal,
  ) => Promise<void>;
  clock?: WorldSessionClock;
}>;

export function initialOwnBeichenPresence(
  position: Pick<WorldRoomPresenceUpdate, "mapId" | "position">,
): ServerWorldPresenceInput {
  return { actorKind: "beichen", beichenPlacementIntent: "initial", ...position,
    pose: "standing", direction: "down", action: "idle", statusText: "",
    furnitureInstanceId: null, usePointId: null };
}

/** Coalesces fixed status labels; the authenticated runtime supplies member identity. */
export function subscribeOwnBeichenPresence(
  options: OwnBeichenPresenceOptions,
): Readonly<{ refresh: () => void; dispose: () => void }> {
  const initialPosition = options.position();
  const session = new WorldRoomSession({
    mode: "server",
    ...(options.clock === undefined ? {} : { clock: options.clock }),
  });
  let desired: Readonly<{
    key: string;
    input: ServerWorldPresenceInput;
  }> | null = null;
  let inFlightKey: string | null = null;
  let publishedKey: string | null = null;
  let flightCancelled = false;

  const schedule = () => session.schedule("own-beichen-presence", 0, publish);
  function publish(): void {
    if (desired === null || inFlightKey !== null || session.disposed) return;
    const intent = desired;
    desired = null;
    inFlightKey = intent.key;
    flightCancelled = false;
    void session
      .request(
        "own-beichen-presence",
        async (signal) => {
          await options.publish(intent.input, signal);
          return intent.key;
        },
        { optional: true },
      )
      .then((key) => {
        if (key !== undefined) publishedKey = key;
      })
      .catch(() => undefined)
      .finally(() => {
        inFlightKey = null;
        flightCancelled = false;
        if (desired !== null && !session.disposed) schedule();
      });
  }
  function queue(force: boolean): void {
    if (session.disposed) return;
    const snapshot = options.store.snapshot();
    if (snapshot === null) {
      desired = null;
      publishedKey = null;
      flightCancelled = true;
      session.cancelTimer("own-beichen-presence");
      session.cancelRequest("own-beichen-presence");
      return;
    }
    const activity = projectBeichenActivitySnapshot(snapshot).beichen;
    if (activity == null) return;
    const input: ServerWorldPresenceInput = {
      actorKind: "beichen",
      beichenPlacementIntent: "status",
      ...initialPosition,
      pose: "standing",
      direction: "down",
      action:
        activity.state === "idle" || activity.state === "away"
          ? "idle"
          : "work",
      statusText: activity.statusText ?? "待命",
      furnitureInstanceId: null,
      usePointId: null,
    };
    const key = JSON.stringify(input);
    if (!force) {
      if (key === desired?.key) return;
      if (!flightCancelled && key === inFlightKey) {
        desired = null;
        return;
      }
      if (inFlightKey === null && key === publishedKey) {
        desired = null;
        session.cancelTimer("own-beichen-presence");
        return;
      }
    }
    desired = { key, input };
    if (inFlightKey === null) schedule();
  }
  session.registerResource(
    "subscription",
    options.store.subscribe(() => queue(false)),
  );
  queue(false);
  return {
    // The existing presence heartbeat renews TTL without another model read.
    refresh: () => queue(true),
    dispose: () => session.dispose(),
  };
}
