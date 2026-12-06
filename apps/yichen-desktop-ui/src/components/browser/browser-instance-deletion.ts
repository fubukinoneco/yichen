import type {
  BrowserInstanceSnapshot,
  BrowserRuntimeSnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";

export interface BrowserInstanceDeletionPort {
  close(browserInstanceId: string): Promise<BrowserRuntimeSnapshot>;
  endControlledInstance?(browserInstanceId: string): Promise<BrowserRuntimeSnapshot>;
}

export class BrowserInstanceDeletionError extends Error {
  constructor(
    readonly code: "projection_persistence_failed" | "runtime_close_failed",
  ) {
    super(code);
    this.name = "BrowserInstanceDeletionError";
  }
}

export type BrowserInstanceDeletionResult = Readonly<{
  snapshot: BrowserRuntimeSnapshot;
  layoutRevision: number;
  appearanceCleanupFailed: boolean;
}>;

export async function deleteBrowserInstance(
  instance: BrowserInstanceSnapshot,
  runtime: BrowserInstanceDeletionPort,
  persistProjectionRemoval: (browserInstanceId: string) => Promise<number>,
  commitRemoval: (browserInstanceId: string, revision: number) => void,
  cleanupAppearance: (browserInstanceId: string) => Promise<void> = async () =>
    undefined,
): Promise<BrowserInstanceDeletionResult> {
  let layoutRevision: number;
  try {
    layoutRevision = await persistProjectionRemoval(
      instance.browser_instance_id,
    );
  } catch {
    throw new BrowserInstanceDeletionError("projection_persistence_failed");
  }
  commitRemoval(instance.browser_instance_id, layoutRevision);
  let snapshot: BrowserRuntimeSnapshot;
  try {
    if (instance.beichen_controlled === true) {
      if (runtime.endControlledInstance === undefined) {
        throw new Error("controlled_instance_management_unavailable");
      }
      snapshot = await runtime.endControlledInstance(instance.browser_instance_id);
    } else {
      snapshot = await runtime.close(instance.browser_instance_id);
    }
  } catch {
    throw new BrowserInstanceDeletionError("runtime_close_failed");
  }
  let appearanceCleanupFailed = false;
  try {
    await cleanupAppearance(instance.browser_instance_id);
  } catch {
    appearanceCleanupFailed = true;
  }
  return { snapshot, layoutRevision, appearanceCleanupFailed };
}
