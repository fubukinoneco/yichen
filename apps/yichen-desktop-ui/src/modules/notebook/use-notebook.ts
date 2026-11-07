import {
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type {
  FlowData,
  NotebookDocument,
  PageSpec,
  PageTemplate,
} from "../../tools/document-core/contracts.js";
import type {
  NotebookPresentation,
  NotebookProjectionLease,
} from "./controller.js";
import { createNotebookSourceProjection } from "./controller.js";
import {
  chooseNativeImport,
  getNotebookController,
  getNotebookRuntimeScopeVersion,
  openSelectedNotebookSource,
  subscribeNotebookRuntimeScope,
} from "./instance-service.js";
import type { NativeOfficeDocument, OfficeDocumentKind } from "../../tools/office/index.js";

export type { SaveState } from "./controller.js";

export function useNotebook(
  instanceId = "notebook-library",
  options: {
    presentation?: NotebookPresentation;
    projection?: "window" | "full_page";
  } = {},
) {
  useSyncExternalStore(
    subscribeNotebookRuntimeScope,
    getNotebookRuntimeScopeVersion,
    getNotebookRuntimeScopeVersion,
  );
  const controller = getNotebookController(instanceId);
  const state = useSyncExternalStore(
    controller.subscribe,
    controller.getSnapshot,
    controller.getSnapshot,
  );
  const projectionId = useId();
  const active = useRef<NotebookProjectionLease | null>(null);
  const [projectionLease, setProjectionLease] =
    useState<NotebookProjectionLease | null>(null);
  const [openingOriginalSource, setOpeningOriginalSource] = useState(false);
  const sourceOpening = useRef<ReturnType<typeof openSelectedNotebookSource> | null>(null);
  const openOriginalSource = () => {
    if (sourceOpening.current) return sourceOpening.current;
    setOpeningOriginalSource(true);
    const pending = openSelectedNotebookSource();
    sourceOpening.current = pending;
    void pending.finally(() => {
      if (sourceOpening.current === pending) {
        sourceOpening.current = null;
        setOpeningOriginalSource(false);
      }
    }).catch(() => {});
    return pending;
  };
  const readOnly = options.presentation === "read";
  useLayoutEffect(() => {
    const lease = controller.attachProjection({
      projectionId: `${options.projection ?? "window"}:${projectionId}`,
      readOnly,
    });
    active.current = lease;
    setProjectionLease(lease);
    void controller.ready().catch(() => {});
    return () => {
      lease.release();
      if (active.current === lease) active.current = null;
    };
  }, [controller, projectionId, options.projection, readOnly]);
  const writable = (): NotebookProjectionLease => {
    const lease = active.current;
    if (!lease || readOnly) throw new Error("notebook.projection_readonly");
    controller.assertWritable(lease);
    return lease;
  };
  const sourceSession = useMemo(
    () =>
      state.sourceSession
        ? createNotebookSourceProjection(state.sourceSession, projectionLease)
        : null,
    [state.sourceSession, projectionLease],
  );
  useLayoutEffect(() => {
    if (state.sourceSession && projectionLease?.isCurrent()) {
      void controller
        .setSourcePresentation(options.presentation ?? "full", projectionLease)
        .catch(() => {});
    }
  }, [controller, state.sourceSession, projectionLease, options.presentation]);
  return {
    ...state,
    sourceSession,
    current: controller.current,
    controller,
    projectionLease,
    refreshTemplates: () => controller.refreshTemplates(),
    mutate: (change: (draft: NotebookDocument) => void, group?: string) =>
      controller.mutate(change, group, writable()),
    flush: () => {
      if (state.office) writable();
      return controller.flush();
    },
    select: (id: string) => controller.select(id, active.current ?? undefined),
    add: (
      title: string,
      content?: FlowData,
      page?: PageSpec,
      template?: PageTemplate,
      kind: "paged" | "canvas" = "paged",
    ) => controller.add(title, content, page, template, kind, writable()),
    addCopy: (source: NotebookDocument, title: string) =>
      controller.addCopy(source, title, writable()),
    addOffice: (kind: OfficeDocumentKind, title: string) => controller.addOffice(kind, title, writable()),
    importOffice: (document: NativeOfficeDocument) => controller.importOffice(document, writable()),
    importNativeCopy: (bytes: Uint8Array, displayName: string) => controller.importNativeCopy(bytes, displayName, writable()),
    copyOffice: (title?: string) => controller.copyOffice(title, writable()),
    renameOffice: (title: string) => controller.renameOffice(title, writable()),
    officeUndo: () => controller.officeStep("undo", writable()),
    officeRedo: () => controller.officeStep("redo", writable()),
    readOfficeSnapshot: () => controller.readOfficeSnapshot(active.current ?? undefined),
    enableOfficeSourceWriteBack: () => controller.enableOfficeSourceWriteBack(writable()),
    saveTemplate: (template: PageTemplate) =>
      controller.saveTemplate(template, writable()),
    deleteTemplate: (id: string) => controller.deleteTemplate(id, writable()),
    recoverDraft: (id: string) => controller.recoverDraft(id, writable()),
    showLibrary: () => controller.showLibrary(active.current ?? undefined),
    restoreCurrentBinding: () =>
      controller.restoreCurrentBinding(active.current ?? undefined),
    readConflictBaseline: () => controller.readConflictBaseline(),
    undo: () => controller.step("undo", writable()),
    redo: () => controller.step("redo", writable()),
    exportBytes: (
      bytes: Uint8Array,
      name: string,
      mime: string,
      extension: string,
    ) => controller.exportBytes(bytes, name, mime, extension),
    chooseNativeImport,
    openOriginalSource,
    openingOriginalSource,
  };
}
