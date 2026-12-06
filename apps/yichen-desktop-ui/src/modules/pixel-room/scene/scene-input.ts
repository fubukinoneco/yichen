export interface SceneTap {
  time: number;
  x: number;
  y: number;
}

export function scenePointerIntent(
  editing: boolean,
  button: number,
  pointerType: string,
): "pan" | "command" | "none" {
  if (pointerType === "touch" || button === 1 || (!editing && button === 0))
    return "pan";
  if (button === 2 || (editing && button === 0)) return "command";
  return "none";
}

export function sceneClickCommand(
  editing: boolean,
  button: number,
  detail: number,
  pointerType: string,
): "primary" | "none" {
  return editing && button === 0 && detail > 0 && pointerType !== "touch"
    ? "primary"
    : "none";
}

export function sceneTouchCommand(
  editing: boolean,
  previous: SceneTap | null,
  next: SceneTap,
): "primary" | "context" | "pending" {
  if (editing) return "primary";
  if (
    previous &&
    next.time - previous.time < 400 &&
    next.time >= previous.time &&
    Math.hypot(next.x - previous.x, next.y - previous.y) < 16
  )
    return "context";
  return "pending";
}
