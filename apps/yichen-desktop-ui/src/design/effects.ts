export type StandardEffect =
  | "none"
  | "fade_in"
  | "corner_pop"
  | "press_feedback";

export const standardEffects = Object.freeze({
  none: { animated: false },
  fade_in: { animated: true },
  corner_pop: { animated: true },
  press_feedback: { animated: true },
} satisfies Record<StandardEffect, Readonly<{ animated: boolean }>>);

export function effectAttributes(effect: StandardEffect): Readonly<{
  "data-effect": StandardEffect;
}> {
  return { "data-effect": effect };
}
