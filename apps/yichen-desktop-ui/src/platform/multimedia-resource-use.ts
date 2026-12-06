import type {
  ResourceUseModuleOpenTicket, ResourceUseModuleOpenResult, ResourceUseModuleMediaOpenResult,
  ResourceUseTarget,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ResourcePort, ResourceRef, ResolveResult } from "../modules/multimedia/contracts.js";
import { resourceKey } from "../modules/multimedia/contracts.js";
import { confirmResourceUseModuleOpen, desktopResourceUseRuntime, desktopResourceMediaRuntime, isResourceUseAcceptanceUnknown,
  type ResourceUseModuleAcceptance, type ResourceUseRuntimePort } from "./resource-use.js";

export function mediaResourceRef(target: ResourceUseTarget): ResourceRef {
  if (target.kind === "local") {
    if (target.item_id === null) throw new Error("resource.use_media_item_required");
    return { kind: "local", resourceId: String(target.resource_id), itemId: target.item_id };
  }
  return { kind: "external", providerId: target.module_id, resourceId: String(target.module_resource_id) };
}

export function mediaResourceTarget(ref: ResourceRef): ResourceUseTarget {
  if (ref.kind === "preview") throw new Error("resource.use_preview_not_available");
  const id = Number(ref.resourceId);
  if (!Number.isSafeInteger(id) || id <= 0 || String(id) !== ref.resourceId) throw new Error("resource.use_reference_invalid");
  return ref.kind === "local" ? { kind: "local", resource_id: id, item_id: ref.itemId }
    : { kind: "external", module_id: ref.providerId, module_resource_id: id };
}

export function mediaOpenedReceipt(instanceId: string, opened: ResourceUseModuleMediaOpenResult): ResourceUseModuleOpenResult {
  return { status: "opened", instance_id: instanceId, session_id: opened.source.source_id,
    capabilities: ["open", "play"], reference_ownership: "transferred" };
}

export interface PreparedMediaUse {
  ticket: ResourceUseModuleOpenTicket;
  opened: ResourceUseModuleMediaOpenResult | null;
  acceptance?: ResourceUseModuleAcceptance;
}

export function createMultimediaResourcePort(options: {
  personId: string;
  workspaceId: string;
  isCurrent(): boolean;
  nativeOwnerReleased?(): boolean;
  onOpened?(instanceId: string, ref: ResourceRef, result: ResourceUseModuleMediaOpenResult): void;
  use?: ResourceUseRuntimePort;
  media?: typeof desktopResourceMediaRuntime;
}) {
  const personId = options.personId;
  const workspaceId = options.workspaceId;
  const use = options.use ?? desktopResourceUseRuntime;
  const media = options.media ?? desktopResourceMediaRuntime;
  const prepared = new Map<string, PreparedMediaUse>();
  const failedCleanups = new Set<() => Promise<void>>();
  const key = (id: string, ref: ResourceRef) => JSON.stringify([id, resourceKey(ref)]);
  const requireCurrent = (signal: AbortSignal) => {
    signal.throwIfAborted();
    if (!options.isCurrent()) throw new Error("multimedia.owner_changed");
  };

  async function resolve(ref: ResourceRef, signal: AbortSignal, instanceId: string): Promise<ResolveResult> {
    requireCurrent(signal);
    const target = mediaResourceTarget(ref);
    const pending = prepared.get(key(instanceId, ref));
    let ticket: ResourceUseModuleOpenTicket | null = pending?.ticket ?? null;
    let useId = ticket?.use_id ?? null;
    let opened: ResourceUseModuleMediaOpenResult | null = null;
    let acknowledged = false;
    let released = false;
    let cancelled = false;
    let acceptanceUnknown = false;
    let accepting = false;
    const release = async () => {
      if (!released && opened !== null) {
        if (!options.nativeOwnerReleased?.()) {
          await media.release({ module_id: "system.multimedia", workspace_id: workspaceId,
            instance_id: instanceId, source_id: opened.source.source_id });
        }
        released = true;
      }
      if (pending === undefined && !acknowledged && !accepting && !acceptanceUnknown && !cancelled && useId !== null) {
        if (!options.nativeOwnerReleased?.()) await use.cancel(useId);
        cancelled = true;
      }
    };
    try {
      if (ticket === null) {
        const plan = await use.prepare(target, `media-${crypto.randomUUID()}`, "existing", instanceId);
        useId = plan.use_id;
        requireCurrent(signal);
        if (plan.route !== "module" || plan.module_id !== "system.multimedia") throw new Error("resource.use_media_route_unavailable");
        const dispatched = await use.commit(useId);
        requireCurrent(signal);
        ticket = dispatched.module_open_ticket;
        if (dispatched.phase !== "opening" || ticket === null) throw new Error("resource.use_module_ticket_unavailable");
      }
      if (ticket.module_id !== "system.multimedia" || ticket.source.kind !== "media") throw new Error("resource.use_media_route_unavailable");
      opened = await media.open({ use_id: ticket.use_id, ticket_id: ticket.ticket_id, instance_id: instanceId,
        expected_person_id: personId, expected_workspace_id: workspaceId });
      if (pending) pending.opened = opened;
      requireCurrent(signal);
      const result = opened;
      const acceptedTicket = ticket;
      const accept = async () => {
        requireCurrent(signal);
        if (!acknowledged) {
          accepting = true;
          try {
            const receipt = mediaOpenedReceipt(instanceId, result);
            if (pending?.acceptance) await pending.acceptance.accept(receipt);
            else await confirmResourceUseModuleOpen(use, acceptedTicket, receipt);
            acknowledged = true;
            requireCurrent(signal);
          } catch (error) { acceptanceUnknown ||= isResourceUseAcceptanceUnknown(error); throw error; }
          finally { accepting = false; }
        }
      };
      options.onOpened?.(instanceId, ref, result);
      return { status: "available", resource: { ref, title: result.source.display_name,
        revision: result.source.source_id, mimeType: result.source.mime_type },
        source: { kind: "reference", sourceId: result.source.source_id, url: result.source.url,
          displayName: result.source.display_name, mimeType: result.source.mime_type, sizeBytes: result.source.size_bytes }, accept, release };
    } catch (error) {
      try { await release(); } catch { failedCleanups.add(release); }
      throw error;
    }
  }

  return Object.freeze({
    port: { resolve, async flush() {
      for (const cleanup of failedCleanups) {
        await cleanup();
        failedCleanups.delete(cleanup);
      }
    } } satisfies ResourcePort,
    accept(ticket: ResourceUseModuleOpenTicket, instanceId: string, ref: ResourceRef, acceptance?: ResourceUseModuleAcceptance): PreparedMediaUse {
      if (ticket.module_id !== "system.multimedia" || ticket.source.kind !== "media" ||
        !ticket.source.queue.some(entry => resourceKey(mediaResourceRef(entry.target)) === resourceKey(ref))) throw new Error("resource.use_module_ticket_mismatch");
      const id = key(instanceId, ref);
      if (prepared.has(id)) throw new Error("resource.use_module_open_in_progress");
      const entry: PreparedMediaUse = { ticket, opened: null, ...(acceptance ? { acceptance } : {}) };
      prepared.set(id, entry);
      return entry;
    },
    forget(instanceId: string, ref: ResourceRef, entry: PreparedMediaUse) {
      const id = key(instanceId, ref);
      if (prepared.get(id) === entry) prepared.delete(id);
    },
  });
}
