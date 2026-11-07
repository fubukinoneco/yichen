import type { Live2dControl, Live2dMotionGroup } from "./contracts.js";

export type HiyoriFixedAction = Readonly<{
  action: `live2d.hiyori_m${string}`;
  group: Live2dMotionGroup;
  index: number;
  file: `motions/Hiyori_m${string}.motion3.json`;
  durationMs: number;
}>;

export const HIYORI_FIXED_ACTIONS: readonly HiyoriFixedAction[] = Object.freeze(
  [
    {
      action: "live2d.hiyori_m01",
      group: "Idle",
      index: 0,
      file: "motions/Hiyori_m01.motion3.json",
      durationMs: 4_700,
    },
    {
      action: "live2d.hiyori_m02",
      group: "Idle",
      index: 1,
      file: "motions/Hiyori_m02.motion3.json",
      durationMs: 5_930,
    },
    {
      action: "live2d.hiyori_m03",
      group: "Idle",
      index: 2,
      file: "motions/Hiyori_m03.motion3.json",
      durationMs: 4_200,
    },
    {
      action: "live2d.hiyori_m04",
      group: "TapBody",
      index: 0,
      file: "motions/Hiyori_m04.motion3.json",
      durationMs: 4_430,
    },
    {
      action: "live2d.hiyori_m05",
      group: "Idle",
      index: 3,
      file: "motions/Hiyori_m05.motion3.json",
      durationMs: 8_570,
    },
    {
      action: "live2d.hiyori_m06",
      group: "Idle",
      index: 4,
      file: "motions/Hiyori_m06.motion3.json",
      durationMs: 5_370,
    },
    {
      action: "live2d.hiyori_m07",
      group: "Idle",
      index: 5,
      file: "motions/Hiyori_m07.motion3.json",
      durationMs: 1_900,
    },
    {
      action: "live2d.hiyori_m08",
      group: "Idle",
      index: 6,
      file: "motions/Hiyori_m08.motion3.json",
      durationMs: 2_100,
    },
    {
      action: "live2d.hiyori_m09",
      group: "Idle",
      index: 7,
      file: "motions/Hiyori_m09.motion3.json",
      durationMs: 1_600,
    },
    {
      action: "live2d.hiyori_m10",
      group: "Idle",
      index: 8,
      file: "motions/Hiyori_m10.motion3.json",
      durationMs: 4_170,
    },
  ],
);

const HIYORI_ACTIONS_BY_ID: ReadonlyMap<string, HiyoriFixedAction> = new Map(
  HIYORI_FIXED_ACTIONS.map((entry) => [entry.action, entry]),
);

const HIYORI_ACTIONS_BY_MOTION: ReadonlyMap<string, HiyoriFixedAction> =
  new Map(
    HIYORI_FIXED_ACTIONS.map((entry) => [
      `${entry.group}:${entry.index}`,
      entry,
    ]),
  );

export function resolveHiyoriFixedAction(
  action: string,
): HiyoriFixedAction | null {
  return HIYORI_ACTIONS_BY_ID.get(action) ?? null;
}

export function resolveHiyoriMotion(
  group: Live2dMotionGroup,
  index: number,
): HiyoriFixedAction | null {
  return HIYORI_ACTIONS_BY_MOTION.get(`${group}:${index}`) ?? null;
}

export async function executeHiyoriFixedAction(
  action: string,
  publish: (control: Live2dControl) => unknown | Promise<unknown>,
): Promise<boolean> {
  const resolved = resolveHiyoriFixedAction(action);
  if (resolved === null) return false;
  await publish({
    kind: "motion",
    group: resolved.group,
    index: resolved.index,
  });
  return true;
}
