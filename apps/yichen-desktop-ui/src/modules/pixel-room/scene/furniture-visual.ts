import { clipFrames, DIRECTIONS } from "./animation.js";
import type { Direction, FurnitureDefinition } from "./types.js";

export function defaultFurnitureAnimationAction(
  definition: FurnitureDefinition,
) {
  if (definition.defaultAnimationActionId)
    return definition.actions.find(
      (action) => action.id === definition.defaultAnimationActionId,
    );
  return (
    definition.actions.find(
      (action) =>
        action.animation &&
        DIRECTIONS.some(
          (direction) => clipFrames(action.animation, direction).length,
        ),
    ) ?? definition.actions.find((action) => action.animation)
  );
}

export function defaultFurnitureAnimation(definition: FurnitureDefinition) {
  return defaultFurnitureAnimationAction(definition)?.animation;
}

/** The default shape and a clip's first frame share both pixels and canvas bounds. */
export function furnitureStaticVisual(
  definition: FurnitureDefinition,
  direction: Direction = "down",
) {
  const clip = defaultFurnitureAnimation(definition);
  const image =
    clipFrames(clip, direction)[0] ??
    definition.directionImages?.[direction] ??
    definition.image;
  return { image, frame: true };
}

export function synchronizeFurnitureStatic(
  definition: FurnitureDefinition,
): FurnitureDefinition {
  if (!definition.defaultAnimationActionId) return definition;
  const clip = defaultFurnitureAnimation(definition);
  if (!clip) return definition;
  const directionImages = { ...definition.directionImages };
  for (const direction of DIRECTIONS) {
    const frame = clipFrames(clip, direction)[0];
    if (frame) directionImages[direction] = frame;
  }
  return {
    ...definition,
    image: directionImages.down ?? definition.image,
    directionImages,
  };
}

export function withFurnitureStaticImage(
  definition: FurnitureDefinition,
  direction: Direction,
  image: string,
): FurnitureDefinition {
  const next = {
    ...definition,
    ...(direction === "down" ? { image } : {}),
    directionImages: { ...definition.directionImages, [direction]: image },
  };
  const selected = defaultFurnitureAnimationAction(definition);
  if (!selected?.animation) return next;
  const actions = definition.actions.map((action) => {
    if (action.id !== selected.id || !action.animation) return action;
    const frames = clipFrames(action.animation, direction).slice();
    frames[0] = image;
    return {
      ...action,
      animation: {
        ...action.animation,
        ...(direction === "down" ? { frames } : {}),
        directions: { ...action.animation.directions, [direction]: frames },
      },
    };
  });
  return synchronizeFurnitureStatic({
    ...next,
    actions,
    defaultAnimationActionId: selected.id,
  });
}
