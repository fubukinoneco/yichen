import type { MediaPort, PlaylistPersistence, ResourcePort, TextPort } from "./contracts.js";
import { createMultimediaModule, type MultimediaModule } from "./module/index.js";
import { createPresentationTools } from "./adapters/presentation-tools.js";
import { standardTextDraftPort } from "./adapters/text-tool.js";
import type { MultimediaMediaPortOptions } from "../../tools/media-player/persistent-media-player.js";
import type { MultimediaResourceDetailsPort } from "./resource-details.js";

export interface MultimediaRuntimeOptions {
  resources: ResourcePort;
  persistence: PlaylistPersistence;
  initialInstance?: boolean;
  text?: TextPort;
  mediaOptions?: MultimediaMediaPortOptions;
  createMedia?: (instanceId: string) => MediaPort;
  details?: MultimediaResourceDetailsPort;
}

export function createMultimediaRuntime(options: MultimediaRuntimeOptions) {
  let owner: MultimediaModule | null = null;
  const presentation = createPresentationTools({
    mediaOptions: options.mediaOptions, createMedia: options.createMedia,
    isWriteBlocked: () => owner?.isExitHeld() ?? false,
    onWriteBlocked: () => {
      const message = "正在准备退出，显示资料暂未载入";
      if (owner && owner.snapshot().notice !== message) owner.notify(message);
    },
  });
  const module = createMultimediaModule({
    createMedia: instanceId => presentation.create(instanceId),
    resources: options.resources,
    persistence: options.persistence,
    text: options.text ?? standardTextDraftPort,
    initialInstance: options.initialInstance,
  });
  owner = module;
  const reconcile = () => presentation.reconcile(module.snapshot());
  const unsubscribe = module.subscribe(reconcile);
  reconcile();
  let disposal: Promise<void> | null = null;
  return Object.freeze({
    module,
    presentation,
    details: options.details,
    holdForExit: (timeoutMs?: number) => module.holdForExit(timeoutMs),
    // View cleanup must only detach. The module owner calls this on actual runtime exit.
    dispose(): Promise<void> {
      if (disposal) return disposal;
      unsubscribe();
      module.dispose();
      disposal = module.flush().catch(error => { disposal = null; throw error; });
      return disposal;
    },
  });
}

export type MultimediaRuntime = ReturnType<typeof createMultimediaRuntime>;
