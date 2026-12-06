import type { Actor } from "./types.js";

export const WALK_STEP_MS = 320;
export const WALK_ANIMATION_CYCLE_MS = 480;

export function activeWalkStep(actor: Actor): Actor["walkStep"] {
  return actor.moving ? actor.walkStep : undefined;
}
