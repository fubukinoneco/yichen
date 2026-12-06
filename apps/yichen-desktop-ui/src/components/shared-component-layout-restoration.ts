import type { ComponentLayoutRestoreResult } from "./component-layout-restoration.js";

export type SharedComponentLayoutRestoration = {
  promise: Promise<ComponentLayoutRestoreResult>;
  consumers: number;
  applicationStarted: boolean;
  orphanCompensationStarted: boolean;
};

export function createSharedComponentLayoutRestoration(
  promise: Promise<ComponentLayoutRestoreResult>,
): SharedComponentLayoutRestoration {
  return {
    promise,
    consumers: 0,
    applicationStarted: false,
    orphanCompensationStarted: false,
  };
}

export function retainSharedComponentLayoutRestoration(
  operation: SharedComponentLayoutRestoration,
): () => void {
  operation.consumers += 1;
  let retained = true;
  return () => {
    if (!retained) return;
    retained = false;
    operation.consumers = Math.max(0, operation.consumers - 1);
  };
}

export async function consumeSharedComponentLayoutRestoration(
  operation: SharedComponentLayoutRestoration,
  isActive: () => boolean,
  apply: (result: ComponentLayoutRestoreResult) => void | Promise<void>,
  compensateOrphan: (
    result: ComponentLayoutRestoreResult,
  ) => void | Promise<void>,
): Promise<"applied" | "compensated" | "observed"> {
  const result = await operation.promise;
  if (isActive()) {
    if (operation.applicationStarted) return "observed";
    operation.applicationStarted = true;
    await apply(result);
    return "applied";
  }
  if (
    operation.consumers !== 0 ||
    operation.applicationStarted ||
    operation.orphanCompensationStarted
  ) {
    return "observed";
  }
  operation.orphanCompensationStarted = true;
  await compensateOrphan(result);
  return "compensated";
}
