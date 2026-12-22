import type {
  OfficeEditorHandle,
  OfficeEditorSnapshot,
} from "../contracts/editor.js";
import type { OfficeDocumentKind } from "../contracts/models.js";
import type {
  OfficeCheckpoint,
  OfficeOwnerPort,
  OfficeRevision,
  OfficeSaveRequest,
  OfficeSaveResult,
} from "../contracts/owner.js";
import { cloneNativeOfficeDocument } from "./native-codec.js";

export type OfficeSessionState = Readonly<{
  status: "idle" | "saving" | "conflict" | "uncertain" | "failed";
  revision: OfficeRevision | null;
  pendingOperationId: string | null;
  error: string | null;
}>;

type PendingSave = Readonly<{ request: OfficeSaveRequest; generation: number }>;

export type OfficeSessionOptions = Readonly<{
  checkpoint?: OfficeCheckpoint;
  /** Host-bound writer policy; never supplied by model content or a remote role. */
  canSave?: () => boolean;
  durableCheckpoint?: boolean;
}>;

/** An owner-bound session, independent of whether any particular view is mounted. */
export function createOfficeSession<K extends OfficeDocumentKind>(
  editor: OfficeEditorHandle<K>,
  owner: OfficeOwnerPort,
  initialRevision: OfficeRevision | null,
  options?: OfficeSessionOptions,
) {
  const documentId = editor.read().id;
  const recovered = options?.checkpoint;
  const durableCheckpoint = options?.durableCheckpoint !== false;
  if (!durableCheckpoint && recovered)
    throw new Error("office.checkpoint_unsupported");
  if (recovered && recovered.document.id !== documentId)
    throw new Error("office.checkpoint_identity_mismatch");
  if (recovered && recovered.generation !== editor.getState().generation)
    throw new Error("office.checkpoint_generation_mismatch");
  let state: OfficeSessionState = {
    status: "idle",
    revision: initialRevision,
    pendingOperationId: null,
    error: null,
  };
  let pending: PendingSave | undefined;
  if (recovered?.pendingSave) {
    pending = {
      request: {
        ...recovered.pendingSave.request,
        document: cloneNativeOfficeDocument(
          recovered.pendingSave.request.document,
        ),
      },
      generation: recovered.pendingSave.generation,
    };
    state = {
      ...state,
      status: "uncertain",
      pendingOperationId: recovered.pendingSave.request.operationId,
    };
  }
  let tail = Promise.resolve();
  const listeners = new Set<(state: OfficeSessionState) => void>();
  const assertCanSave = () => {
    if (options?.canSave) {
      if (options.canSave() !== true)
        throw new Error("office.write_not_authorized");
    } else if (editor.getState().readOnly) throw new Error("office.read_only");
  };
  const publish = (patch: Partial<OfficeSessionState>) => {
    state = Object.freeze({ ...state, ...patch });
    for (const listener of listeners) listener(state);
  };
  const serial = <T>(action: () => Promise<T>): Promise<T> => {
    const operation = tail.then(action);
    tail = operation.then(
      () => undefined,
      () => undefined,
    );
    return operation;
  };
  const settle = async (
    result: OfficeSaveResult,
    saved: PendingSave,
  ): Promise<OfficeSaveResult> => {
    if (result.operationId !== saved.request.operationId)
      throw new Error("office.receipt_identity_mismatch");
    if (result.status === "saved") {
      if (durableCheckpoint) {
        await owner.clearCheckpoint(documentId, saved.generation);
        const currentCheckpoint = await owner.loadCheckpoint(documentId);
        if (
          currentCheckpoint?.pendingSave?.request.operationId ===
          saved.request.operationId
        ) {
          const { pendingSave: _completed, ...rest } = currentCheckpoint;
          await owner.checkpoint({ ...rest, baseRevision: result.revision });
        }
      }
      pending = undefined;
      publish({
        status: "idle",
        revision: result.revision,
        pendingOperationId: null,
        error: null,
      });
      editor.acknowledgeSaved(saved.generation);
    } else if (result.status === "conflict") {
      pending = undefined;
      publish({
        status: "conflict",
        pendingOperationId: null,
        error: "office.save_conflict",
      });
    } else if (result.status === "rejected") {
      // Only the original-file owner currently supplies a proven no-effect rejection.
      if (durableCheckpoint) throw new Error("office.rejection_recovery_unavailable");
      pending = undefined;
      publish({ status: "failed", pendingOperationId: null, error: result.code });
    } else {
      publish({
        status: "uncertain",
        pendingOperationId: saved.request.operationId,
        error: null,
      });
    }
    return result;
  };
  const resolvePending = async (): Promise<OfficeSaveResult | null> => {
    if (!pending) return null;
    const saved = pending;
    const result = await owner.queryOperation(saved.request.operationId);
    if (result.operationId !== saved.request.operationId)
      throw new Error("office.receipt_identity_mismatch");
    if (result.status === "not_found" || result.status === "staging") {
      assertCanSave();
      return settle(await owner.save(saved.request), saved);
    }
    return settle(result, saved);
  };
  const preserveFailure = (error: unknown) => {
    publish({
      status: pending ? "uncertain" : "failed",
      pendingOperationId: pending?.request.operationId ?? null,
      error: String(error),
    });
    throw error;
  };
  return Object.freeze({
    editor,
    ownerIdentity: owner.identity,
    getState: () => state,
    subscribe(listener: (state: OfficeSessionState) => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    save: () =>
      serial(async () => {
        try {
          assertCanSave();
          const resolved = await resolvePending();
          if (resolved && resolved.status !== "saved") return resolved;
          const snapshot: OfficeEditorSnapshot<K> = await editor.flush();
          if (snapshot.document.id !== documentId)
            throw new Error("office.document_identity_changed");
          assertCanSave();
          const request: OfficeSaveRequest = {
            operationId: crypto.randomUUID(),
            document: cloneNativeOfficeDocument(snapshot.document),
            expectedRevision: state.revision,
          };
          const saved = { request, generation: snapshot.generation };
          if (durableCheckpoint)
            await owner.checkpoint({
              document: request.document,
              generation: snapshot.generation,
              baseRevision: state.revision,
              pendingSave: saved,
            });
          pending = saved;
          publish({
            status: "saving",
            pendingOperationId: request.operationId,
            error: null,
          });
          return await settle(await owner.save(request), saved);
        } catch (error) {
          return preserveFailure(error);
        }
      }),
    recoverPending: () =>
      serial(async () => {
        try {
          return await resolvePending();
        } catch (error) {
          return preserveFailure(error);
        }
      }),
    checkpoint: () =>
      serial(async () => {
        if (options?.canSave) assertCanSave();
        if (!durableCheckpoint)
          throw new Error("office.checkpoint_unsupported");
        const snapshot = await editor.flush();
        if (snapshot.document.id !== documentId)
          throw new Error("office.document_identity_changed");
        if (options?.canSave) assertCanSave();
        await owner.checkpoint({
          document: cloneNativeOfficeDocument(snapshot.document),
          generation: snapshot.generation,
          baseRevision: state.revision,
          ...(pending ? { pendingSave: pending } : {}),
        });
      }),
    closeView: () => editor.unmount(),
  });
}
