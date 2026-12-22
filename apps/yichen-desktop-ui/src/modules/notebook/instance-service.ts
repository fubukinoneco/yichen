import type { NotebookSourceOpenResult } from "../../../../../.tmp/yichen-contracts/index.js";
import { sameModuleInstanceBinding } from "../fixed-module-window-registry.js";
import {
  detectDocumentFormat,
  resolveDocumentCapabilities,
} from "../../tools/document-capabilities/document-capabilities.js";
import {
  openOriginalDocumentSession,
  type OriginalDocumentSession,
} from "../../tools/document-capabilities/original-document-session.js";
import type { OfficeServiceAdapter } from "../../tools/document-capabilities/office-service-adapter.js";
import {
  createNotebookHostRuntime,
  createNotebookSourceWriter,
  readNotebookSourceSnapshot,
  type NativeImportSelection,
  type NotebookHostRuntime,
  type NotebookSourceWriter,
} from "../../platform/notebook-runtime.js";
import { canRetryNotebookOpen, NotebookController, type NotebookPresentation } from "./controller.js";
import { NotebookRepository } from "./repository.js";
import {
  decodeNativeSnapshot,
  encodeNativeSnapshot,
} from "../../tools/document-core/document-model.js";
import { NotebookOfficeSource } from "./office-source.js";
import { copyNativeOfficeDocument, readNativeOfficeBytes, type NativeOfficeDocument, type OfficeConversionLoss } from "../../tools/office/index.js";

export type NotebookInstanceBinding =
  | { kind: "library" }
  | { kind: "document"; documentId: string }
  | { kind: "source"; sourceId: string };
export interface NotebookProjectionInput {
  moduleId: "system.notebook";
  instanceId: string;
  binding: NotebookInstanceBinding;
  presentation?: NotebookPresentation;
  title?: string;
}
interface OpenCommon {
  source_key: string;
  display_name: string;
  presentation?: NotebookPresentation;
  instanceId?: string;
  instancePolicy?: "reuse_or_create" | "always_create" | "existing";
}
export type NotebookSourceOpenInput = OpenCommon &
  (
    | {
        kind: "original_file";
        read_reference_id: string;
        write_reference_id?: string | null;
        mime_type?: string | null;
        size_bytes?: number | null;
        original_extension?: string | null;
      }
    | { kind: "artifact" | "field"; text: string; mime_type?: string | null }
  );
export interface NotebookSourceOpenOutcome {
  status: "opened";
  instanceId: string;
  sessionId: string;
  capabilities: string[];
  reused: boolean;
  referenceOwnership: "transferred" | "unused" | "none";
}
export interface NotebookRuntimePorts extends NotebookHostRuntime {
  office?: OfficeServiceAdapter;
}
type ProjectionHost = (input: NotebookProjectionInput) => Promise<void>;
type ReferenceReleaser = (references: readonly string[]) => Promise<boolean>;
interface SourceEntry {
  key: string;
  controller: NotebookController;
  session: OriginalDocumentSession | null;
  writer: NotebookSourceWriter | null;
  references: readonly string[];
  sourceSessionId: string;
}
interface RepositoryOpenAttempt {
  promise: Promise<NotebookRepository>;
  canRetry: boolean;
}
interface InstanceRestoreAttempt {
  promise: Promise<NotebookController>;
  explicit: boolean;
  binding: NotebookInstanceBinding;
}

let ports: NotebookRuntimePorts = createNotebookHostRuntime();
let scopeKey = "unbound";
let scopeVersion = 0;
let controllers = new Map<string, NotebookController>();
let sources = new Map<string, SourceEntry>();
const opening = new Map<string, Promise<NotebookSourceOpenOutcome>>();
const scopeListeners = new Set<() => void>();
const retiredControllers: NotebookController[] = [];
let repository: RepositoryOpenAttempt | null = null;
let projectionHost: { callback: ProjectionHost } | null = null;
let referenceReleaser: { callback: ReferenceReleaser } | null = null;
let runtimeFlush: Promise<void> | null = null;
const referenceReleasers = new Set<ReferenceReleaser>();
const hydrated = new WeakSet<NotebookController>();
const restoring = new WeakMap<NotebookController, InstanceRestoreAttempt>();

export function subscribeNotebookRuntimeScope(
  listener: () => void,
): () => void {
  scopeListeners.add(listener);
  return () => scopeListeners.delete(listener);
}
export function getNotebookRuntimeScopeVersion(): number {
  return scopeVersion;
}

export function resetNotebookRuntimeScope(nextScopeKey: string): void {
  if (scopeKey === nextScopeKey) return;
  scopeKey = nextScopeKey;
  scopeVersion++;
  for (const controller of controllers.values()) {
    controller.retire();
    retiredControllers.push(controller);
  }
  controllers = new Map();
  sources = new Map();
  repository = null;
  for (const listener of scopeListeners) listener();
}

/** Host/test composition root. Runtime state is never owned by a React tree. */
export function configureNotebookRuntimePorts(
  next: NotebookRuntimePorts,
): void {
  ports = next;
  resetNotebookRuntimeScope(`ports-${crypto.randomUUID()}`);
}

export function getNotebookController(
  instanceId = "notebook-library",
): NotebookController {
  if (
    !/^[a-zA-Z0-9_.:-]{1,128}$/.test(instanceId) ||
    instanceId === "." ||
    instanceId === ".."
  )
    throw new Error("notebook.invalid_instance_id");
  const existing = controllers.get(instanceId);
  if (existing) return existing;
  if (runtimeFlush) throw new Error("notebook.runtime_flush_in_progress");
  const acceptedPorts = ports;
  const acceptedScope = scopeVersion;
  const controller = new NotebookController({
    instanceId,
    repository: async (retryOpen) => {
      const assertCurrentScope = () => {
        if (acceptedScope !== scopeVersion) throw new Error("notebook.scope_changed");
      };
      assertCurrentScope();
      let attempt = repository;
      // A rejected inspect is shared too, until an explicit open may try that exact condition again.
      if (!attempt || (retryOpen && attempt.canRetry)) {
        const opening: RepositoryOpenAttempt = {
          promise: Promise.resolve().then(() => {
            assertCurrentScope();
            return NotebookRepository.open(acceptedPorts.native);
          }),
          canRetry: false,
        };
        repository = attempt = opening;
        void opening.promise.catch(error => {
          if (repository === opening && acceptedScope === scopeVersion)
            opening.canRetry = canRetryNotebookOpen(error);
        });
      }
      try {
        return await attempt.promise;
      } finally {
        assertCurrentScope();
      }
    },
    exportBytes: (...args) => acceptedPorts.exportBytes(...args),
  });
  controllers.set(instanceId, controller);
  return controller;
}

export async function restoreNotebookInstance(
  input: { instanceId: string; binding: NotebookInstanceBinding },
  options?: { retryOpen?: true },
): Promise<NotebookController> {
  const acceptedScope = scopeVersion;
  const controller = getNotebookController(input.instanceId);
  const inFlight = restoring.get(controller);
  if (inFlight) return inFlight.promise;
  const task = (async () => {
    await controller.ready(options);
    if (acceptedScope !== scopeVersion) throw new Error("notebook.scope_changed");
    // Persisted layout is only a cold-start hint. A mounted session is the current authority.
    if (
      hydrated.has(controller) ||
      controller.currentBinding.kind !== "library"
    )
      return controller;
    if (input.binding.kind === "source") {
      if (controller.getSnapshot().source?.sourceId !== input.binding.sourceId)
        throw new Error("notebook.source_authorization_required");
    } else if (input.binding.kind === "document")
      await controller.select(input.binding.documentId);
    if (acceptedScope !== scopeVersion) throw new Error("notebook.scope_changed");
    hydrated.add(controller);
    return controller;
  })();
  const attempt = { promise: task, explicit: options?.retryOpen === true, binding: input.binding };
  restoring.set(controller, attempt);
  try {
    return await task;
  } finally {
    if (restoring.get(controller) === attempt) restoring.delete(controller);
  }
}

/** A failed, still-mounted view can follow an explicit reopen, but cannot start one. */
export function subscribeNotebookInstanceReopen(
  input: { instanceId: string; binding: NotebookInstanceBinding },
  listener: { ready: (controller: NotebookController) => void; failed: (error: unknown) => void },
): () => void {
  const controller = controllers.get(input.instanceId);
  if (!controller) return () => {};
  const acceptedScope = scopeVersion;
  let observed: InstanceRestoreAttempt | undefined;
  let restored = false;
  let active = true;
  const stop = () => { active = false; unsubscribe(); };
  const isCurrent = () => active && acceptedScope === scopeVersion && !controller.getSnapshot().retired;
  const observe = () => {
    if (!isCurrent()) { stop(); return; }
    if (restored) {
      // A library launch can switch away from a document selected during startup.
      if (!sameModuleInstanceBinding(controller.currentBinding, input.binding)) return;
      stop();
      listener.ready(controller);
      return;
    }
    const attempt = restoring.get(controller);
    if (controller.getSnapshot().saveState !== "loading" || !attempt?.explicit || attempt === observed ||
        !sameModuleInstanceBinding(attempt.binding, input.binding)) return;
    observed = attempt;
    void attempt.promise.then(() => {
      restored = true;
      observe();
    }, error => {
      if (isCurrent()) listener.failed(error);
    });
  };
  const unsubscribe = controller.subscribe(observe);
  observe();
  return stop;
}

export async function prepareNotebookProjectionHandoff(
  instanceId: string,
): Promise<void> {
  const controller = controllers.get(instanceId);
  if (controller) await controller.prepareHandoff();
}

/** Exit/logout durability gate, not a business close or an implicit original-file save. */
export function flushNotebookRuntime(): Promise<void> {
  if (runtimeFlush) return runtimeFlush;
  const acceptedScope = scopeVersion;
  const current = [...controllers.values()];
  const retired = [...retiredControllers];
  const task = (async () => {
    if (opening.size) throw new Error("notebook.source_open_in_progress");
    await Promise.all(current.map(controller => controller.prepareHandoff()));
    if (acceptedScope !== scopeVersion || current.length !== controllers.size)
      throw new Error("notebook.scope_changed");
    const unlock: (() => void)[] = [];
    try {
      for (const controller of current) unlock.push(controller.lockRuntimeFlush());
      const results = await Promise.allSettled([
        ...retired.map(controller => controller.waitForAcceptedSaves()),
        ...current.map(controller => controller.flush({ preserveOriginalSources: true })),
      ]);
      const failure = results.find(result => result.status === "rejected");
      if (failure?.status === "rejected") throw failure.reason;
      if (acceptedScope !== scopeVersion) throw new Error("notebook.scope_changed");
    } finally {
      for (const release of unlock) release();
    }
  })();
  runtimeFlush = task;
  void task.finally(() => { if (runtimeFlush === task) runtimeFlush = null; }).catch(() => {});
  return task;
}

export function setNotebookProjectionHost(
  callback: ProjectionHost,
): () => void {
  const registration = { callback };
  projectionHost = registration;
  return () => {
    if (projectionHost === registration) projectionHost = null;
  };
}

/** The resource adapter must scope this callback to its own ticket, not arbitrary capabilities. */
export function setNotebookSourceReferenceReleaser(
  callback: (references: readonly string[]) => Promise<void>,
): () => void {
  const wrapped: ReferenceReleaser = async (references) => {
    await callback(references);
    return true;
  };
  const registration = { callback: wrapped };
  referenceReleaser = registration;
  return () => {
    if (referenceReleaser === registration) referenceReleaser = null;
  };
}

export function addNotebookSourceReferenceReleaser(
  callback: ReferenceReleaser,
): () => void {
  referenceReleasers.add(callback);
  return () => referenceReleasers.delete(callback);
}

async function releaseSourceReferences(
  references: readonly string[],
): Promise<void> {
  for (const callback of referenceReleasers)
    if (await callback(references)) return;
  if (referenceReleaser && (await referenceReleaser.callback(references)))
    return;
  throw new Error("notebook.source_reference_release_unavailable");
}

function inputReferences(input: NotebookSourceOpenInput): readonly string[] {
  return input.kind === "original_file"
    ? [
        ...new Set(
          [input.read_reference_id, input.write_reference_id].filter(
            (value): value is string => !!value,
          ),
        ),
      ]
    : [];
}

function enabledCapabilities(entry: SourceEntry): string[] {
  const capabilities =
    entry.session?.getSnapshot().capabilities ??
    entry.controller.getSnapshot().sourceCapabilities;
  return capabilities
    ? Object.entries(capabilities.actions)
        .filter(([, value]) => value.enabled)
        .map(([name]) => name)
    : [];
}

async function showSource(
  entry: SourceEntry,
  presentation: NotebookPresentation,
): Promise<void> {
  const acceptedScope = scopeVersion;
  const host = projectionHost;
  if (!host) throw new Error("notebook.projection_host_unavailable");
  await entry.controller.prepareHandoff();
  if (
    acceptedScope !== scopeVersion ||
    entry.controller.getSnapshot().retired ||
    projectionHost !== host
  )
    throw new Error("notebook.scope_changed");
  await entry.controller.activateSource(entry.key);
  if (entry.session) await entry.controller.setSourcePresentation(presentation);
  const canPresent = entry.controller.canPresent(presentation);
  if (!canPresent.available)
    throw new Error(
      `notebook.presentation_unavailable:${canPresent.reason ?? presentation}`,
    );
  if (
    acceptedScope !== scopeVersion ||
    entry.controller.getSnapshot().retired ||
    projectionHost !== host
  )
    throw new Error("notebook.scope_changed");
  const title = entry.controller.getSnapshot().source?.displayName;
  await host.callback({
    moduleId: "system.notebook",
    instanceId: entry.controller.instanceId,
    binding: { kind: "source", sourceId: entry.key },
    presentation,
    ...(title ? { title } : {}),
  });
}

export async function openNotebookSource(
  input: NotebookSourceOpenInput,
): Promise<NotebookSourceOpenOutcome> {
  if (runtimeFlush) throw new Error("notebook.runtime_flush_in_progress");
  if (
    !/^[A-Za-z0-9_.:-]{1,128}$/.test(input.source_key) ||
    input.source_key === "." ||
    input.source_key === ".." ||
    !input.display_name ||
    input.display_name.length > 4096
  )
    throw new Error("notebook.invalid_source");
  const policy = input.instancePolicy ?? "reuse_or_create";
  const initialScope = scopeVersion;
  const key = `${initialScope}:${input.kind}:${input.source_key}`;
  const existing =
    policy === "always_create"
      ? undefined
      : input.instanceId
        ? [...sources.values()].find(
            (value) =>
              value.controller.instanceId === input.instanceId &&
              value.key === input.source_key,
          )
        : sources.get(key);
  if (existing) {
    await showSource(existing, input.presentation ?? "read");
    if (initialScope !== scopeVersion)
      throw new Error("notebook.scope_changed");
    return {
      status: "opened",
      instanceId: existing.controller.instanceId,
      sessionId: existing.sourceSessionId,
      capabilities: enabledCapabilities(existing),
      reused: true,
      referenceOwnership: input.kind === "original_file" ? "unused" : "none",
    };
  }
  if (policy === "existing")
    throw new Error("notebook.existing_source_instance_unavailable");
  // Each route has its own capability ownership. Concurrent duplicate opens wait for the first,
  // then release only the second route's unused references via its scoped adapter.
  const inFlight = policy === "always_create" ? undefined : opening.get(key);
  if (inFlight) {
    await inFlight;
    return openNotebookSource(input);
  }
  const capturedPorts = ports;
  const task = (async (): Promise<NotebookSourceOpenOutcome> => {
    const instanceId = input.instanceId ?? `notebook-${crypto.randomUUID()}`;
    if (controllers.has(instanceId))
      throw new Error("notebook.instance_binding_conflict");
    const controller = getNotebookController(instanceId);
    let opened: NotebookSourceOpenResult | null = null;
    let session: OriginalDocumentSession | null = null;
    let writer: NotebookSourceWriter | null = null;
    let committed = false;
    try {
      await controller.ready({ retryOpen: true });
      if (initialScope !== scopeVersion)
        throw new Error("notebook.scope_changed");
      if (input.kind === "original_file") {
        opened = await capturedPorts.source.invoke<NotebookSourceOpenResult>(
          "notebook.source_open",
          {
            read_reference_id: input.read_reference_id,
            write_reference_id: input.write_reference_id ?? null,
          },
        );
        const bytes = await readNotebookSourceSnapshot(
          capturedPorts.source,
          opened,
        );
        writer = createNotebookSourceWriter(capturedPorts.source, opened);
        // ZIP magic selects the execution thread, never the document format or a write grant.
        const zip = bytes[0] === 0x50 && bytes[1] === 0x4b && ((bytes[2] === 0x03 && bytes[3] === 0x04) || (bytes[2] === 0x05 && bytes[3] === 0x06));
        const detection = zip
          ? await (await (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool().loadOfficeExchange()).detectOfficeSourceFormat(opened.display_name, bytes, input.mime_type ? { mimeType: input.mime_type } : {})
          : await detectDocumentFormat({ name: opened.display_name, bytes, ...(input.mime_type ? { mimeType: input.mime_type } : {}) });
        if (detection.format === "native") {
          let envelope = decodeNativeSnapshot(
            new TextDecoder("utf-8", { fatal: true }).decode(bytes),
          );
          let baselineId = opened.baseline.version_id;
          const targetWriter = writer;
          const capabilities = resolveDocumentCapabilities({
            detection,
            source: {
              readable: true,
              writeAuthorized: opened.save_supported,
              actualWritable: opened.save_supported,
            },
            engines: { readerAvailable: true },
          });
          await controller.setNativeSource({
            source: {
              kind: "original_file",
              sourceId: input.source_key,
              displayName: input.display_name,
              format: "native",
            },
            document: envelope.document,
            capabilities,
            readCurrent: async () => {
              const fresh =
                await capturedPorts.source.invoke<NotebookSourceOpenResult>(
                  "notebook.source_open",
                  {
                    read_reference_id: input.read_reference_id,
                    write_reference_id: null,
                  },
                );
              try {
                return decodeNativeSnapshot(
                  new TextDecoder("utf-8", { fatal: true }).decode(
                    await readNotebookSourceSnapshot(
                      capturedPorts.source,
                      fresh,
                    ),
                  ),
                ).document;
              } finally {
                await capturedPorts.source.invoke("notebook.source_close", {
                  session_id: fresh.session_id,
                });
              }
            },
            save: async (document, expectedRevision, operationId) => {
              if (!capabilities.actions.save.enabled)
                throw new Error("notebook.source_readonly");
              if (expectedRevision !== envelope.document.revision)
                throw new Error("notebook.source_baseline_mismatch");
              if (expectedRevision >= Number.MAX_SAFE_INTEGER)
                throw new Error("notebook.revision_exhausted");
              const saved = { ...document, revision: expectedRevision + 1 };
              const next = { ...envelope, document: saved };
              const receipt = await targetWriter.write(
                new TextEncoder().encode(encodeNativeSnapshot(next)),
                baselineId,
                { operationId },
              );
              envelope = next;
              baselineId = receipt.baselineId;
              return saved;
            },
          });
        } else if (detection.format === "native_office" || detection.format === "xlsx" || detection.format === "pptx") {
          const format = detection.format, targetWriter = writer;
          const readOffice = async (name: string, sourceBytes: Uint8Array): Promise<{ document: NativeOfficeDocument; losses: readonly OfficeConversionLoss[] }> => {
            if (format === "native_office") {
              const result = readNativeOfficeBytes(sourceBytes);
              if (result.status !== "opened") throw result.error;
              return { document: result.document, losses: [] };
            }
            const tool = (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool();
            const exchange = await tool.loadOfficeExchange();
            const result = await (format === "xlsx" ? exchange.importXlsx(name, sourceBytes) : exchange.importPptx(name, sourceBytes));
            return { document: result.document, losses: result.losses };
          };
          const imported = await readOffice(input.display_name, bytes);
          const source = new NotebookOfficeSource({ sourceId: input.source_key, displayName: input.display_name,
            format, detection, document: imported.document, importLosses: imported.losses, bytes, opened, writer: targetWriter,
            identity: controller.getOfficeOwnerIdentity(), readCurrent: async () => {
              const fresh = await capturedPorts.source.invoke<NotebookSourceOpenResult>("notebook.source_open", {
                read_reference_id: input.read_reference_id, write_reference_id: null,
              });
              try {
                const current = await readOffice(fresh.display_name, await readNotebookSourceSnapshot(capturedPorts.source, fresh));
                return format === "native_office" ? current.document : copyNativeOfficeDocument(current.document, { id: imported.document.id });
              } finally { await capturedPorts.source.invoke("notebook.source_close", { session_id: fresh.session_id }); }
            },
          });
          await controller.setOfficeSource(source);
        } else
          session = await openOriginalDocumentSession({
            source: {
              sourceId: opened.session_id,
              displayName: opened.display_name,
              ...(input.mime_type ? { mimeType: input.mime_type } : {}),
              baselineId: opened.baseline.version_id,
              writeSupported: opened.save_supported,
              actualWritable: opened.save_supported,
              ...(opened.save_unavailable_reason
                ? { readonlyReason: opened.save_unavailable_reason }
                : {}),
            },
            bytes,
            ...(opened.save_supported ? { write: writer.write } : {}),
            ...(capturedPorts.office ? { office: capturedPorts.office } : {}),
          });
      } else {
        // Artifact/field text has no original-file authority, including when its title resembles a path.
        session = await openOriginalDocumentSession({
          source: {
            sourceId: `artifact-${crypto.randomUUID()}`,
            displayName: "extracted-text.txt",
            mimeType: "text/plain",
            baselineId: `artifact-baseline-${crypto.randomUUID()}`,
            writeSupported: false,
            actualWritable: false,
            readonlyReason: "artifact_readonly",
          },
          bytes: new TextEncoder().encode(input.text),
        });
      }
      if (session) {
        const state = session.getSnapshot();
        if (!state.capabilities.actions.read.enabled)
          throw new Error(
            `notebook.source_unavailable:${state.capabilities.actions.read.reason ?? "unsupported"}`,
          );
        if (state.sourceText === null && !state.officeSession)
          await session.getReader();
      }
      if (initialScope !== scopeVersion)
        throw new Error("notebook.scope_changed");
      if (session)
        await controller.setSource(
          {
            kind: input.kind,
            sourceId: input.source_key,
            displayName: input.display_name,
          },
          session,
        );
      const entry: SourceEntry = {
        key: input.source_key,
        controller,
        session,
        writer,
        references: inputReferences(input),
        sourceSessionId: opened?.session_id ?? controller.sessionId,
      };
      // Register before projection mount so restore(source binding) finds this ready session.
      const mapKey = policy === "always_create" ? `${key}:${instanceId}` : key;
      sources.set(mapKey, entry);
      hydrated.add(controller);
      try {
        await showSource(entry, input.presentation ?? "read");
      } catch (error) {
        sources.delete(mapKey);
        throw error;
      }
      if (initialScope !== scopeVersion)
        throw new Error("notebook.scope_changed");
      committed = true;
      return {
        status: "opened",
        instanceId,
        sessionId: entry.sourceSessionId,
        capabilities: enabledCapabilities(entry),
        reused: false,
        referenceOwnership:
          input.kind === "original_file" ? "transferred" : "none",
      };
    } finally {
      if (!committed) {
        if (session) await session.dispose().catch(() => {});
        if (opened)
          await capturedPorts.source
            .invoke("notebook.source_close", { session_id: opened.session_id })
            .catch(() => {});
        controller.retire();
        if (controllers.get(instanceId) === controller)
          controllers.delete(instanceId);
        // The route's failure acknowledgement owns reference revocation; do not touch another route.
      }
    }
  })();
  opening.set(key, task);
  try {
    return await task;
  } finally {
    if (opening.get(key) === task) opening.delete(key);
  }
}

/** Explicit business close, never called by renderer cleanup. */
export async function closeNotebookSource(instanceId: string): Promise<void> {
  const entries = [...sources.entries()].filter(
    ([, entry]) => entry.controller.instanceId === instanceId,
  );
  for (const [key, entry] of entries) {
    await entry.controller.prepareHandoff();
    await entry.controller.activateSource(entry.key);
    await entry.controller.flush();
    // Reconciling an earlier commit does not also save edits made while it was pending.
    if (entry.session?.getSnapshot().dirty) throw new Error("notebook.unsaved_original_source");
    if (entry.writer && !(await entry.writer.close()))
      throw new Error("notebook.source_close_pending");
    if (entry.session) await entry.session.dispose();
    if (entry.references.length) {
      await releaseSourceReferences(entry.references);
    }
    sources.delete(key);
    entry.controller.retire();
    controllers.delete(instanceId);
  }
}

export async function openSelectedNotebookSource(): Promise<NotebookSourceOpenOutcome | null> {
  if (runtimeFlush) throw new Error("notebook.runtime_flush_in_progress");
  const acceptedPorts = ports;
  const acceptedScope = scopeVersion;
  const selected = await acceptedPorts.chooseOriginalSource();
  if (!selected) return null;
  const references = [...new Set([selected.read_reference_id, selected.write_reference_id].filter((value): value is string => !!value))];
  const owned = new Set(references);
  const unregister = addNotebookSourceReferenceReleaser(async requested => {
    if (!owned.size || requested.length !== owned.size || [...owned].some(reference => !requested.includes(reference))) return false;
    await acceptedPorts.releaseOriginalSourceReferences(requested);
    owned.clear();
    unregister();
    return true;
  });
  let opened: NotebookSourceOpenOutcome;
  try {
    if (acceptedScope !== scopeVersion) throw new Error("notebook.scope_changed");
    opened = await openNotebookSource({
      kind: "original_file",
      ...selected,
      source_key: `notebook-selected-${crypto.randomUUID()}`,
      presentation: "full",
    });
  } catch (error) {
    await releaseSourceReferences(references);
    throw error;
  }
  if (opened.referenceOwnership !== "transferred") await releaseSourceReferences(references);
  return opened;
}

export function chooseNativeImport(): Promise<NativeImportSelection | null> {
  return ports.chooseNativeImport();
}
export function getNotebookFileImportPort(): NotebookRuntimePorts["fileImport"] {
  return ports.fileImport;
}
export function exportNotebookBytes(
  bytes: Uint8Array,
  name: string,
  mime: string,
  extension: string,
): Promise<"saved" | "cancelled"> {
  return ports.exportBytes(bytes, name, mime, extension);
}
