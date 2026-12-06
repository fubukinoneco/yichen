import { flushNotebookRuntime } from "../modules/notebook/notebook-runtime.js";
import { flushDesktopMultimedia, holdDesktopMultimediaForExit } from "./multimedia-runtime.js";
import { synchronizeAllComponentProjectionHandoffs } from "../components/component-projection-handoff.js";
import { settlePrivateComposerWrites } from "../modules/conversation/private-composer.js";

export async function settlePersonalModuleWrites(flushers: readonly (() => Promise<void>)[]): Promise<void> {
  const settled = await Promise.allSettled(flushers.map(flush => Promise.resolve().then(flush)));
  const failures = settled.filter((result): result is PromiseRejectedResult => result.status === "rejected");
  if (failures.length === 0) return;
  if (failures.some(result => result.reason instanceof Error && result.reason.message === "notebook.unsaved_original_source")) {
    throw new Error("notebook.unsaved_original_source");
  }
  throw new Error("desktop.personal_modules_unsettled", { cause: failures[0]?.reason });
}

export function flushPersonalModules(reason: "app_exit" | "identity_logout" = "app_exit"): Promise<void> {
  return settlePersonalModuleWrites([flushNotebookRuntime, flushDesktopMultimedia, settlePrivateComposerWrites,
    () => synchronizeAllComponentProjectionHandoffs(reason)]);
}

export async function preparePersonalModuleExit(
  reason: "app_exit" | "identity_logout" = "app_exit",
  ports = { hold: holdDesktopMultimediaForExit, flush: flushPersonalModules },
): Promise<{ release(): void }> {
  const hold = await ports.hold();
  try {
    await ports.flush(reason);
    return hold;
  } catch (error) {
    hold.release();
    throw error;
  }
}
