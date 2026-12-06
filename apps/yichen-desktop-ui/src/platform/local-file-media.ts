import type { LocalFileMediaSourceOpenRequest, MediaSourceOpenResult, ModuleLocalFileMediaSourceOpenRequest } from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type LocalFileMediaSeed = Readonly<Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id">>;
export type OpenLocalFileMedia = (seed: LocalFileMediaSeed) => Promise<void>;

export function captureLocalFileMediaSeed(seed: LocalFileMediaSeed): LocalFileMediaSeed {
  return Object.freeze({ view: Object.freeze({ view_ref: seed.view.view_ref, page_generation: seed.view.page_generation }),
    entry_ref: seed.entry_ref, expected_revision: seed.expected_revision, kind: seed.kind });
}

export function openModuleLocalFileMedia(request: ModuleLocalFileMediaSourceOpenRequest): Promise<MediaSourceOpenResult> {
  return invokeDesktopCommand("media_source_open_module_local_file", "media_source.open_module_local_file", request);
}
