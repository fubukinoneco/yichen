import type { PlanningRuntimePort } from "./api.js";
import type { PlanningOpenTarget } from "./planning-page.js";

export type PlanningScopedOpenTarget = Readonly<{
  runtime: PlanningRuntimePort;
  target: PlanningOpenTarget | undefined;
}>;

export function planningOpenTargetForRuntime(
  runtime: PlanningRuntimePort | null,
  bound: PlanningScopedOpenTarget | undefined,
): PlanningOpenTarget | undefined {
  return runtime !== null && bound?.runtime === runtime
    ? bound.target
    : undefined;
}

const runtimeKeys = new WeakMap<PlanningRuntimePort, number>();
let nextRuntimeKey = 0;

export function planningRuntimeViewKey(runtime: PlanningRuntimePort): number {
  let key = runtimeKeys.get(runtime);
  if (key === undefined) {
    key = ++nextRuntimeKey;
    runtimeKeys.set(runtime, key);
  }
  return key;
}
