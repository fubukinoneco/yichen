import {
  ANIMATED_FURNITURE,
  type AnimatedFurnitureId,
  DIRECTIONS,
} from "./animation.js";
import type { AnimationClip, Direction } from "./types.js";

export function furnitureFrame(
  id: AnimatedFurnitureId,
  direction: Direction,
  frame = 0,
) {
  return `anim:furniture:${id}:${direction}:${frame}`;
}

interface FurnitureAssets {
  directionImages: Record<Direction, string>;
  clips: Record<string, AnimationClip>;
  defaultClip: string;
}

export function furniturePresetAssets(id: AnimatedFurnitureId): FurnitureAssets;
export function furniturePresetAssets(id: string): FurnitureAssets | undefined;
export function furniturePresetAssets(id: string): FurnitureAssets | undefined {
  if (!ANIMATED_FURNITURE.includes(id as AnimatedFurnitureId)) return undefined;
  const furnitureId = id as AnimatedFurnitureId;
  const directionImages = Object.fromEntries(
    DIRECTIONS.map((direction) => [
      direction,
      furnitureFrame(furnitureId, direction),
    ]),
  ) as Record<Direction, string>;
  const clip = (frames: number[], playback: "loop" | "once" = "loop") => {
    const directions = Object.fromEntries(
      DIRECTIONS.map((direction) => [
        direction,
        frames.map((frame) => furnitureFrame(furnitureId, direction, frame)),
      ]),
    ) as Record<Direction, string[]>;
    return {
      frames: directions.down,
      directions,
      frameMs: 1_000,
      playback,
    } as AnimationClip;
  };
  const clips: Record<string, AnimationClip> = {};
  if (id === "chair") clips.sit = clip([0]);
  if (id === "lamp") {
    clips.off = clip([0]);
    clips.on = clip([1]);
  }
  if (id === "tv") {
    clips.stop = clip([0]);
    clips.play = clip([1, 2, 3]);
  }
  if (id === "fireplace") {
    clips.off = clip([0]);
    clips.warm = clip([1, 2, 3]);
  }
  if (id === "cabinet") {
    clips.close = clip([0]);
    clips.open = clip([1]);
  }
  const defaultClip =
    id === "tv"
      ? "play"
      : id === "fireplace"
        ? "warm"
        : id === "lamp"
          ? "off"
          : id === "cabinet"
            ? "close"
            : "sit";
  for (const direction of DIRECTIONS)
    directionImages[direction] =
      clips[defaultClip]!.directions![direction]![0]!;
  return { directionImages, clips, defaultClip };
}
