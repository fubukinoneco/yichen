import type { AiAvatarDesktopPetSettings } from "./contracts.js";
import {
  type DesktopPetActionCue,
  type ResolvedDesktopPetAction,
  resolveDesktopPetAction,
} from "./desktop-pet-pack.js";

export type DesktopPetPoint = Readonly<{ x: number; y: number }>;
export type DesktopPetVelocity = DesktopPetPoint;

export type DesktopPetVisibleWindow = Readonly<{
  x: number;
  y: number;
  width: number;
  height: number;
}>;

export type DesktopPetWorkArea = DesktopPetVisibleWindow;

export type DesktopPetWindowEnvironment = Readonly<{
  position: DesktopPetPoint;
  size: Readonly<{ width: number; height: number }>;
  workArea: DesktopPetWorkArea;
  workAreas?: readonly DesktopPetWorkArea[];
  visibleWindows?: readonly DesktopPetVisibleWindow[];
}>;

export type DesktopPetFrame = Readonly<{
  cue: DesktopPetActionCue;
  rowIndex: number;
  columnIndex: number;
}>;

export type DesktopPetEngineStep = Readonly<{
  frame: DesktopPetFrame;
  moveTo: DesktopPetPoint | null;
  locomotion: "ground" | "climbing" | "descending" | "grabbed";
}>;

type Direction = -1 | 1;
type Locomotion = DesktopPetEngineStep["locomotion"];

const MAX_STEP_MS = 100;
const ROAM_SPEED_PX_PER_SECOND = 46;
const CLIMB_SPEED_PX_PER_SECOND = 62;
const DESCEND_SPEED_PX_PER_SECOND = 96;
const THROW_GRAVITY_PX_PER_SECOND_SQUARED = 980;
const THROW_HORIZONTAL_DRAG_PER_SECOND = 0.72;
const MAX_THROW_HORIZONTAL_SPEED = 900;
const MAX_THROW_VERTICAL_SPEED = 1_200;
const MAX_CLIMB_DURATION_MS = 8_000;
const RANDOM_ACTION_MIN_MS = 8_000;
const RANDOM_ACTION_SPAN_MS = 9_000;
const RANDOM_ACTIONS: readonly DesktopPetActionCue[] = [
  "wave",
  "jump",
  "wait",
  "review",
];

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.max(minimum, Math.min(maximum, value));
}

function safeTime(value: number): number {
  return Number.isFinite(value) ? Math.max(0, value) : 0;
}

function actionDuration(action: ResolvedDesktopPetAction): number {
  return action.frameDurationsMs.reduce((total, value) => total + value, 0);
}

function validWorkArea(area: DesktopPetWorkArea): boolean {
  return (
    Number.isFinite(area.x) &&
    Number.isFinite(area.y) &&
    Number.isFinite(area.width) &&
    Number.isFinite(area.height) &&
    area.width > 0 &&
    area.height > 0
  );
}

function workAreaIntersection(
  position: DesktopPetPoint,
  size: Readonly<{ width: number; height: number }>,
  area: DesktopPetWorkArea,
): number {
  const left = Math.max(position.x, area.x);
  const top = Math.max(position.y, area.y);
  const right = Math.min(position.x + size.width, area.x + area.width);
  const bottom = Math.min(position.y + size.height, area.y + area.height);
  return Math.max(0, right - left) * Math.max(0, bottom - top);
}

export function resolveDesktopPetActiveWorkArea(
  position: DesktopPetPoint,
  size: Readonly<{ width: number; height: number }>,
  fallback: DesktopPetWorkArea,
  workAreas: readonly DesktopPetWorkArea[],
): DesktopPetWorkArea {
  const areas = workAreas.filter(validWorkArea).slice(0, 16);
  if (areas.length === 0) return fallback;
  const centerX = position.x + size.width / 2;
  const centerY = position.y + size.height / 2;
  const containing = areas.find(
    (area) =>
      centerX >= area.x &&
      centerX < area.x + area.width &&
      centerY >= area.y &&
      centerY < area.y + area.height,
  );
  if (containing !== undefined) return containing;

  let best = fallback;
  let bestIntersection = -1;
  for (const area of areas) {
    const intersection = workAreaIntersection(position, size, area);
    if (intersection > bestIntersection) {
      best = area;
      bestIntersection = intersection;
    }
  }
  return best;
}

function horizontalNeighbor(
  workArea: DesktopPetWorkArea,
  direction: Direction,
  position: DesktopPetPoint,
  size: Readonly<{ width: number; height: number }>,
  workAreas: readonly DesktopPetWorkArea[],
): DesktopPetWorkArea | null {
  const boundary = direction === 1 ? workArea.x + workArea.width : workArea.x;
  const centerY = position.y + size.height / 2;
  let best: DesktopPetWorkArea | null = null;
  let bestOverlap = -1;
  for (const candidate of workAreas.slice(0, 16)) {
    if (!validWorkArea(candidate) || candidate === workArea) continue;
    const candidateBoundary =
      direction === 1 ? candidate.x : candidate.x + candidate.width;
    if (Math.abs(candidateBoundary - boundary) > 2) continue;
    const overlap =
      Math.min(workArea.y + workArea.height, candidate.y + candidate.height) -
      Math.max(workArea.y, candidate.y);
    if (
      overlap <= 0 ||
      centerY < candidate.y ||
      centerY >= candidate.y + candidate.height
    ) {
      continue;
    }
    if (overlap > bestOverlap) {
      best = candidate;
      bestOverlap = overlap;
    }
  }
  return best;
}

function approach(value: number, target: number, distance: number): number {
  if (value < target) return Math.min(target, value + distance);
  if (value > target) return Math.max(target, value - distance);
  return value;
}

export function resolveDesktopPetFrame(
  cue: DesktopPetActionCue,
  elapsedMs: number,
): DesktopPetFrame {
  const action = resolveDesktopPetAction(cue);
  if (action === null) {
    throw new Error(`desktop_pet.action_unavailable:${cue}`);
  }
  const duration = Math.max(1, actionDuration(action));
  let remaining =
    action.playback === "loop"
      ? safeTime(elapsedMs) % duration
      : Math.min(safeTime(elapsedMs), duration - 1);
  let columnIndex = action.usedColumns - 1;
  for (let index = 0; index < action.usedColumns; index += 1) {
    const frameDuration = action.frameDurationsMs[index] ?? 1;
    if (remaining < frameDuration) {
      columnIndex = index;
      break;
    }
    remaining -= frameDuration;
  }
  return { cue, rowIndex: action.rowIndex, columnIndex };
}

export function resolveVisibleWindowClimbEdge(
  position: DesktopPetPoint,
  size: Readonly<{ width: number; height: number }>,
  direction: Direction,
  nextX: number,
  workArea: DesktopPetWindowEnvironment["workArea"],
  visibleWindows: readonly DesktopPetVisibleWindow[],
): Readonly<{ x: number; targetY: number }> | null {
  const minimumX = workArea.x;
  const maximumX = Math.max(minimumX, workArea.x + workArea.width - size.width);
  const minimumY = workArea.y;
  const maximumY = Math.max(
    minimumY,
    workArea.y + workArea.height - size.height,
  );
  let best: Readonly<{ x: number; targetY: number }> | null = null;
  for (const windowRect of visibleWindows.slice(0, 24)) {
    if (
      !Number.isFinite(windowRect.x) ||
      !Number.isFinite(windowRect.y) ||
      !Number.isFinite(windowRect.width) ||
      !Number.isFinite(windowRect.height) ||
      windowRect.width < 96 ||
      windowRect.height < 64 ||
      position.y + size.height <= windowRect.y + 8 ||
      position.y >= windowRect.y + windowRect.height - 8
    ) {
      continue;
    }
    const edgeX =
      direction === 1
        ? windowRect.x - size.width
        : windowRect.x + windowRect.width;
    const crossed =
      direction === 1
        ? edgeX >= position.x - 1 && edgeX <= nextX + 2
        : edgeX <= position.x + 1 && edgeX >= nextX - 2;
    if (!crossed || edgeX < minimumX || edgeX > maximumX) continue;
    const candidate = {
      x: edgeX,
      targetY: clamp(windowRect.y - size.height, minimumY, maximumY),
    };
    if (
      best === null ||
      (direction === 1 ? candidate.x < best.x : candidate.x > best.x)
    ) {
      best = candidate;
    }
  }
  return best;
}

export class DesktopPetMotionEngine {
  #settings: AiAvatarDesktopPetSettings;
  #random: () => number;
  #cue: DesktopPetActionCue = "idle";
  #cueStartedAt = 0;
  #direction: Direction = 1;
  #locomotion: Locomotion = "ground";
  #climbStartedAt = 0;
  #climbX: number | null = null;
  #climbTargetY: number | null = null;
  #lastStepAt = 0;
  #nextRandomActionAt = 0;
  #autonomousPausedUntil = 0;
  #manualLoop = false;
  #throwVelocity: DesktopPetVelocity | null = null;

  constructor(
    settings: AiAvatarDesktopPetSettings,
    random: () => number = Math.random,
  ) {
    this.#settings = settings;
    this.#random = random;
  }

  applySettings(settings: AiAvatarDesktopPetSettings): void {
    this.#settings = settings;
    if (!settings.roamDesktop && this.#locomotion !== "grabbed") {
      this.#locomotion = "ground";
      this.#throwVelocity = null;
      this.#manualLoop = false;
      this.#setCue("idle", this.#lastStepAt);
    }
  }

  perform(cue: DesktopPetActionCue, nowMs: number): void {
    const action = resolveDesktopPetAction(cue);
    if (action === null)
      throw new Error(`desktop_pet.action_unavailable:${cue}`);
    const now = safeTime(nowMs);
    this.#manualLoop = action.playback === "loop" && cue !== "idle";
    if (cue === "roam-left" || cue === "drag-left") this.#direction = -1;
    if (cue === "roam-right" || cue === "drag-right") this.#direction = 1;
    if (cue === "climb-window") {
      this.#locomotion = "climbing";
      this.#throwVelocity = null;
      this.#climbStartedAt = now;
      this.#climbX = null;
      this.#climbTargetY = null;
    }
    this.#setCue(cue, now);
  }

  clearAction(nowMs: number): void {
    this.#manualLoop = false;
    this.#autonomousPausedUntil = 0;
    this.#resumeAutonomous(safeTime(nowMs));
  }

  beginGrab(nowMs: number): void {
    if (!this.#settings.mouseGrab) return;
    const now = safeTime(nowMs);
    this.#locomotion = "grabbed";
    this.#throwVelocity = null;
    this.#manualLoop = false;
    this.#setCue("grab", now);
  }

  endGrab(
    nowMs: number,
    releaseVelocity: DesktopPetVelocity = { x: 0, y: 0 },
    allowThrow = true,
  ): void {
    if (this.#locomotion !== "grabbed") return;
    const now = safeTime(nowMs);
    this.#locomotion = "descending";
    this.#manualLoop = false;
    const throwing = this.#settings.throwOnRelease && allowThrow;
    this.#throwVelocity = throwing
      ? {
          x: clamp(
            releaseVelocity.x,
            -MAX_THROW_HORIZONTAL_SPEED,
            MAX_THROW_HORIZONTAL_SPEED,
          ),
          y: clamp(
            releaseVelocity.y,
            -MAX_THROW_VERTICAL_SPEED,
            MAX_THROW_VERTICAL_SPEED,
          ),
        }
      : null;
    this.#setCue(throwing ? "throw" : "recover", now);
    this.#autonomousPausedUntil =
      now + this.#currentActionDuration().durationMs;
  }

  step(
    nowMs: number,
    environment: DesktopPetWindowEnvironment,
  ): DesktopPetEngineStep {
    const now = safeTime(nowMs);
    if (this.#lastStepAt === 0) {
      this.#lastStepAt = now;
      this.#nextRandomActionAt = this.#nextRandomAt(now);
      this.#resumeAutonomous(now);
    }
    const elapsedMs = clamp(now - this.#lastStepAt, 0, MAX_STEP_MS);
    this.#lastStepAt = now;
    this.#finishOneShotAction(now);

    let moveTo: DesktopPetPoint | null = null;
    if (this.#locomotion !== "grabbed") {
      moveTo = this.#advanceMovement(now, elapsedMs, environment);
      this.#maybeStartRandomAction(now);
    }

    return {
      frame: resolveDesktopPetFrame(this.#cue, now - this.#cueStartedAt),
      moveTo,
      locomotion: this.#locomotion,
    };
  }

  #advanceMovement(
    now: number,
    elapsedMs: number,
    environment: DesktopPetWindowEnvironment,
  ): DesktopPetPoint | null {
    const { size, position } = environment;
    const workAreas = environment.workAreas ?? [environment.workArea];
    const workArea = resolveDesktopPetActiveWorkArea(
      position,
      size,
      environment.workArea,
      workAreas,
    );
    const minimumX = workArea.x;
    const maximumX = Math.max(
      minimumX,
      workArea.x + workArea.width - size.width,
    );
    const minimumY = workArea.y;
    const maximumY = Math.max(
      minimumY,
      workArea.y + workArea.height - size.height,
    );
    const seconds = elapsedMs / 1_000;

    if (this.#locomotion === "climbing") {
      const climbX =
        this.#climbX ?? (this.#direction === 1 ? maximumX : minimumX);
      const climbTargetY =
        this.#climbTargetY ?? Math.max(minimumY, position.y - 96);
      const y = clamp(
        position.y - CLIMB_SPEED_PX_PER_SECOND * seconds,
        climbTargetY,
        maximumY,
      );
      const climbFinished =
        now - this.#climbStartedAt >= MAX_CLIMB_DURATION_MS ||
        y <= climbTargetY + 0.5;
      if (climbFinished) {
        this.#locomotion = "descending";
        this.#direction = this.#direction === 1 ? -1 : 1;
        this.#setCue("jump", now);
      }
      return {
        x: clamp(climbX, minimumX, maximumX),
        y,
      };
    }

    if (this.#locomotion === "descending") {
      if (this.#throwVelocity !== null) {
        const velocity = this.#throwVelocity;
        let nextVelocityX =
          velocity.x * THROW_HORIZONTAL_DRAG_PER_SECOND ** seconds;
        let nextVelocityY =
          velocity.y + THROW_GRAVITY_PX_PER_SECOND_SQUARED * seconds;
        let x = position.x + nextVelocityX * seconds;
        let y =
          position.y +
          velocity.y * seconds +
          0.5 * THROW_GRAVITY_PX_PER_SECOND_SQUARED * seconds * seconds;
        if (x <= minimumX || x >= maximumX) {
          x = clamp(x, minimumX, maximumX);
          nextVelocityX *= -0.42;
          this.#direction = nextVelocityX < 0 ? -1 : 1;
        }
        if (y <= minimumY) {
          y = minimumY;
          nextVelocityY = Math.abs(nextVelocityY) * 0.3;
        }
        if (y >= maximumY) {
          y = maximumY;
          this.#throwVelocity = null;
          this.#locomotion = "ground";
          this.#resumeAutonomous(now);
        } else {
          this.#throwVelocity = { x: nextVelocityX, y: nextVelocityY };
        }
        return { x, y };
      }
      const x = clamp(
        position.x +
          this.#direction * ROAM_SPEED_PX_PER_SECOND * 0.55 * seconds,
        minimumX,
        maximumX,
      );
      const y = clamp(
        position.y + DESCEND_SPEED_PX_PER_SECOND * seconds,
        minimumY,
        maximumY,
      );
      if (y >= maximumY - 0.5) {
        this.#locomotion = "ground";
        this.#resumeAutonomous(now);
      }
      return { x, y };
    }

    if (
      !this.#settings.roamDesktop ||
      this.#manualLoop ||
      now < this.#autonomousPausedUntil
    ) {
      return null;
    }

    const nextX =
      position.x + this.#direction * ROAM_SPEED_PX_PER_SECOND * seconds;
    const visibleWindowEdge = this.#settings.climbWindows
      ? resolveVisibleWindowClimbEdge(
          position,
          size,
          this.#direction,
          nextX,
          workArea,
          environment.visibleWindows ?? [],
        )
      : null;
    if (visibleWindowEdge !== null) {
      this.#locomotion = "climbing";
      this.#throwVelocity = null;
      this.#climbStartedAt = now;
      this.#climbX = visibleWindowEdge.x;
      this.#climbTargetY = visibleWindowEdge.targetY;
      this.#setCue("climb-window", now);
      return { x: visibleWindowEdge.x, y: position.y };
    }
    const neighbor = horizontalNeighbor(
      workArea,
      this.#direction,
      position,
      size,
      workAreas,
    );
    if (neighbor !== null) {
      const boundary =
        this.#direction === 1 ? workArea.x + workArea.width : workArea.x;
      const portalX = boundary - size.width / 2;
      const crossed =
        this.#direction === 1 ? nextX >= portalX : nextX <= portalX;
      const lowerX =
        this.#direction === 1 ? minimumX : neighbor.x - size.width / 2;
      const upperX =
        this.#direction === 1
          ? neighbor.x + neighbor.width - size.width / 2
          : maximumX;
      const targetY = neighbor.y + neighbor.height - size.height;
      const intendedCue = this.#direction === 1 ? "roam-right" : "roam-left";
      if (this.#cue !== intendedCue) this.#setCue(intendedCue, now);
      return {
        x: clamp(nextX, lowerX, upperX),
        y: crossed
          ? approach(position.y, targetY, DESCEND_SPEED_PX_PER_SECOND * seconds)
          : maximumY,
      };
    }
    const reachedEdge =
      (this.#direction === -1 && nextX <= minimumX) ||
      (this.#direction === 1 && nextX >= maximumX);
    if (reachedEdge) {
      const edgeX = this.#direction === -1 ? minimumX : maximumX;
      if (this.#settings.climbWindows && maximumY > minimumY + 32) {
        this.#locomotion = "climbing";
        this.#throwVelocity = null;
        this.#climbStartedAt = now;
        this.#climbX = edgeX;
        this.#climbTargetY = Math.max(minimumY, position.y - 96);
        this.#setCue("climb-window", now);
        return { x: edgeX, y: clamp(position.y, minimumY, maximumY) };
      }
      this.#direction = this.#direction === 1 ? -1 : 1;
      this.#setCue(this.#direction === 1 ? "roam-right" : "roam-left", now);
      return { x: edgeX, y: maximumY };
    }

    const intendedCue = this.#direction === 1 ? "roam-right" : "roam-left";
    if (this.#cue !== intendedCue) this.#setCue(intendedCue, now);
    return {
      x: clamp(nextX, minimumX, maximumX),
      y: maximumY,
    };
  }

  #maybeStartRandomAction(now: number): void {
    if (
      !this.#settings.randomActions ||
      this.#manualLoop ||
      this.#locomotion !== "ground" ||
      now < this.#nextRandomActionAt
    ) {
      return;
    }
    const actionIndex = Math.min(
      RANDOM_ACTIONS.length - 1,
      Math.floor(clamp(this.#random(), 0, 0.999_999) * RANDOM_ACTIONS.length),
    );
    const cue = RANDOM_ACTIONS[actionIndex] ?? "wave";
    this.#setCue(cue, now);
    this.#autonomousPausedUntil =
      now + this.#currentActionDuration().durationMs;
    this.#nextRandomActionAt = this.#nextRandomAt(this.#autonomousPausedUntil);
  }

  #finishOneShotAction(now: number): void {
    const current = this.#currentActionDuration();
    if (
      current.playback === "once" &&
      now - this.#cueStartedAt >= current.durationMs &&
      this.#locomotion === "ground"
    ) {
      this.#resumeAutonomous(now);
    }
  }

  #resumeAutonomous(now: number): void {
    if (this.#locomotion === "grabbed") return;
    this.#setCue(
      this.#settings.roamDesktop
        ? this.#direction === 1
          ? "roam-right"
          : "roam-left"
        : "idle",
      now,
    );
  }

  #setCue(cue: DesktopPetActionCue, now: number): void {
    if (this.#cue === cue) return;
    this.#cue = cue;
    this.#cueStartedAt = now;
  }

  #currentActionDuration(): Readonly<{
    durationMs: number;
    playback: "loop" | "once";
  }> {
    const action = resolveDesktopPetAction(this.#cue);
    if (action === null) {
      return { durationMs: 1, playback: "once" };
    }
    return {
      durationMs: actionDuration(action),
      playback: action.playback,
    };
  }

  #nextRandomAt(now: number): number {
    return (
      now +
      RANDOM_ACTION_MIN_MS +
      clamp(this.#random(), 0, 1) * RANDOM_ACTION_SPAN_MS
    );
  }
}
