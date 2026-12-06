import {
  ACTOR_ACTIONS,
  type Actor,
  type ActorActionId,
  type AnimationClip,
  type Direction,
} from "./types.js";

export const DIRECTIONS: readonly Direction[] = ["down", "left", "up", "right"];
export const ANIMATED_FURNITURE = [
  "chair",
  "tv",
  "fireplace",
  "cabinet",
  "lamp",
] as const;
export type AnimatedFurnitureId = (typeof ANIMATED_FURNITURE)[number];
const EMPTY_FRAMES: string[] = [];

export function clipFrames(
  clip: AnimationClip | undefined,
  direction: Direction = "down",
): string[] {
  return clip?.directions?.[direction] ?? clip?.frames ?? EMPTY_FRAMES;
}

export interface AnimationAsset {
  kind: "actor" | "furniture";
  id: string;
  action?: ActorActionId | undefined;
  direction: Direction;
  frame: number;
}

export function parseAnimationAsset(value: string): AnimationAsset | null {
  const parts = value.split(":");
  if (parts[0] !== "anim") return null;
  if (parts[1] === "actor" && parts.length >= 6) {
    const [action, direction, frame] = parts.slice(-3);
    const id = parts.slice(2, -3).join(":");
    if (
      id.length > 0 &&
      id.length <= 192 &&
      /^[A-Za-z0-9._:-]+$/.test(id) &&
      migratedActorAction(action) &&
      DIRECTIONS.includes(direction as Direction) &&
      frame !== undefined &&
      /^[0-9]$/.test(frame)
    ) {
      return {
        kind: "actor",
        id,
        action: migratedActorAction(action),
        direction: direction as Direction,
        frame: Number(frame),
      };
    }
  }
  if (
    parts[1] === "furniture" &&
    parts.length === 5 &&
    ANIMATED_FURNITURE.includes(parts[2] as AnimatedFurnitureId) &&
    DIRECTIONS.includes(parts[3] as Direction) &&
    parts[4] !== undefined &&
    /^[0-9]$/.test(parts[4])
  ) {
    return {
      kind: "furniture",
      id: parts[2]!,
      direction: parts[3] as Direction,
      frame: Number(parts[4]),
    };
  }
  return null;
}

export function isAnimationAssetReference(value: string): boolean {
  return parseAnimationAsset(value) !== null;
}

export function actorActionFor(actor: Actor): ActorActionId {
  if (actor.moving) return "walk";
  if (actor.action === "work" && actor.pose === "sitting") return "work-seated";
  if (actor.action && ACTOR_ACTIONS.includes(actor.action)) return actor.action;
  if (actor.pose === "sitting") return "sit";
  if (actor.pose === "lying") return "lie";
  return "idle";
}

export function migratedActorAction(value: unknown): ActorActionId | undefined {
  if (typeof value !== "string") return undefined;
  if (ACTOR_ACTIONS.includes(value as ActorActionId))
    return value as ActorActionId;
  switch (value) {
    case "read":
      return "work";
    case "think":
    case "talk":
      return "idle";
    case "sleep":
      return "lie";
    default:
      return undefined;
  }
}

export interface AnimationClock {
  now: () => number;
  schedule: (callback: () => void, delay: number) => unknown;
  cancel: (handle: unknown) => void;
}

export interface AnimationTiming {
  cycleDurationMs?: number | undefined;
  startedAt?: number | undefined;
}

interface Subscriber {
  frames: number;
  frameMs: number;
  playback: "loop" | "once";
  index: number;
  due: number;
  update: (index: number) => void;
}

/** One deadline timer serves all changing sprites, including editor previews. */
export class AnimationScheduler {
  private readonly subscribers = new Map<number, Subscriber>();
  private nextId = 1;
  private timer: unknown = null;
  private deadline = 0;
  private paused = false;
  private frameUpdates = 0;
  private failedSubscriptions = 0;

  constructor(
    private readonly clock: AnimationClock = {
      now: () => performance.now(),
      schedule: (callback, delay) => setTimeout(callback, delay),
      cancel: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
    },
  ) {}

  subscribe(
    frames: number,
    frameMs: number,
    playback: "loop" | "once",
    update: (index: number) => void,
    timing: AnimationTiming = {},
  ): () => void {
    const count = Math.max(0, Math.min(10, Math.floor(frames)));
    if (count < 2) return () => {};
    const id = this.nextId++;
    const timedCycle =
      Number.isFinite(timing.cycleDurationMs) && timing.cycleDurationMs! > 0;
    // Gait timing is independent of tile travel; passive furniture and idle clips keep their slow frame budget.
    const interval = timedCycle
      ? Math.min(10_000, Math.max(100, timing.cycleDurationMs!)) / count
      : Math.min(
          10_000,
          Math.max(500, Number.isFinite(frameMs) ? frameMs : 1_000),
        );
    const now = this.clock.now();
    const start =
      timedCycle && Number.isFinite(timing.startedAt)
        ? Math.min(now, timing.startedAt!)
        : now;
    const elapsed = Math.max(0, Math.floor((now - start) / interval));
    const index =
      playback === "once" ? Math.min(count - 1, elapsed) : elapsed % count;
    if (index > 0) {
      try {
        update(index);
      } catch {
        this.failedSubscriptions += 1;
        return () => {};
      }
    }
    if (playback === "once" && index === count - 1) return () => {};
    this.subscribers.set(id, {
      frames: count,
      frameMs: interval,
      playback,
      index,
      due: start + (elapsed + 1) * interval,
      update,
    });
    this.plan();
    return () => {
      this.subscribers.delete(id);
      this.plan();
    };
  }

  setPaused(paused: boolean): void {
    if (this.paused === paused) return;
    this.paused = paused;
    if (!paused) {
      const now = this.clock.now();
      for (const subscriber of this.subscribers.values())
        subscriber.due = now + subscriber.frameMs;
    }
    this.plan();
  }

  getDiagnostics() {
    return {
      activeTimers: Number(this.timer !== null),
      subscriptions: this.subscribers.size,
      frameUpdates: this.frameUpdates,
      failedSubscriptions: this.failedSubscriptions,
      paused: this.paused,
    };
  }

  dispose(): void {
    this.subscribers.clear();
    this.plan();
  }

  private plan(): void {
    let earliest = Infinity;
    if (!this.paused)
      for (const subscriber of this.subscribers.values())
        earliest = Math.min(earliest, subscriber.due);
    if (this.timer !== null && earliest === this.deadline) return;
    if (this.timer !== null) this.clock.cancel(this.timer);
    this.timer = null;
    this.deadline = earliest;
    if (!Number.isFinite(earliest)) return;
    this.timer = this.clock.schedule(
      () => this.tick(),
      Math.max(1, earliest - this.clock.now()),
    );
  }

  private tick(): void {
    this.timer = null;
    const now = this.clock.now();
    for (const [id, subscriber] of this.subscribers) {
      if (subscriber.due > now) continue;
      // Long browser stalls skip frames instead of generating a burst of callbacks.
      const elapsed =
        Math.floor((now - subscriber.due) / subscriber.frameMs) + 1;
      subscriber.index =
        subscriber.playback === "once"
          ? Math.min(subscriber.frames - 1, subscriber.index + elapsed)
          : (subscriber.index + elapsed) % subscriber.frames;
      subscriber.due += elapsed * subscriber.frameMs;
      if (
        subscriber.playback === "once" &&
        subscriber.index === subscriber.frames - 1
      )
        this.subscribers.delete(id);
      this.frameUpdates += 1;
      try {
        subscriber.update(subscriber.index);
      } catch {
        this.failedSubscriptions += 1;
        this.subscribers.delete(id);
      }
    }
    this.plan();
  }
}
