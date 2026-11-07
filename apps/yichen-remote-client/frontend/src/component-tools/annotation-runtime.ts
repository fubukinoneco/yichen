import type { AnnotationScope, AnnotationStoreHandle } from "../../../../yichen-desktop-ui/src/tools/annotation-store/index.js";
import { componentToolDispatcher, requireToolCallback } from "./dispatcher.js";
export type * from "../../../../yichen-desktop-ui/src/tools/annotation-store/index.js";

export const ANNOTATION_STORE_MAX_BODY_CHARS = 8_192;
export const ANNOTATION_STORE_MAX_PAGE_SIZE = 50;

export function createAnnotationStore(candidate: AnnotationScope): AnnotationStoreHandle {
  const port = componentToolDispatcher();
  const object = candidate.object === undefined ? undefined : Object.freeze({
    kind: candidate.object.kind,
    sha256: candidate.object.sha256,
  });
  const scope = Object.freeze({ componentId: candidate.componentId, instanceId: candidate.instanceId, object });
  if (object !== undefined && (!/^[0-9a-f]{64}$/u.test(object.sha256) ||
      !((scope.componentId === "yichen.reader" && object.kind === "reader_document_sha256") ||
        (scope.componentId === "yichen.video_player" && object.kind === "video_content_sha256")))) {
    throw new Error("annotation_store.object_invalid");
  }
  let store: AnnotationStoreHandle | undefined;
  const requireStore = (operation: "list" | "upsert" | "delete") => {
    port.authorize(scope, `yichen.annotation_store.${operation}`);
    if (object === undefined) throw new Error("annotation_store.object_not_ready");
    store ??= requireToolCallback(port.providers.annotations.createStore)({ ...port.scope, object });
    return store;
  };
  return Object.freeze<AnnotationStoreHandle>({
    durability: "persistent",
    objectScopeRequired: true,
    list: (options) => port.settle(requireStore("list").list(options)),
    upsert: (input) => port.settle(requireStore("upsert").upsert(input)),
    deleteRecord: (input) => port.settle(requireStore("delete").deleteRecord(input)),
  });
}
