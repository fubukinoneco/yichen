import type { ResourceIndexViewSection, ResourceManagerResourceInfo } from "../../../../.tmp/yichen-contracts/index.js";
import { resourceKey, type ResourceRef } from "../modules/multimedia/contracts.js";
import type { MultimediaResourceDetailsPort, ResourceCommentMaterial, ResourceDetailField } from "../modules/multimedia/resource-details.js";
import { resourceManagerRuntime, type ResourceManagerRuntimePort } from "./resource-manager-runtime.js";

function display(value: unknown): string {
  const result = typeof value === "string" ? value : JSON.stringify(value, null, 2) ?? "null";
  if (result.length > 262_144) throw new Error("multimedia.resource_detail_value_limit");
  return result;
}
function fields(sections: ReadonlyArray<ResourceIndexViewSection>): ResourceDetailField[] {
  if (sections.reduce((sum, section) => sum + section.fields.length, 0) > 2000) throw new Error("multimedia.resource_detail_field_limit");
  return sections.flatMap(section => section.fields.map(field => ({ key: field.stable_field_key, stage: section.stage_id,
    definition: display(field.current_definition ?? field.frozen_definition),
    values: field.values.map(display), provenance: field.provenance.map(display) })));
}
function commentMaterials(sections: ReadonlyArray<ResourceIndexViewSection>): ResourceCommentMaterial[] {
  return sections.flatMap(section => section.fields.filter(field => field.stable_field_key === "comment").flatMap(field =>
    field.values.map((value, index) => {
      const entry = value !== null && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
      return { id: `${section.record_id}:${field.stable_field_key}:${index}`, kind: "reference" as const,
        title: typeof entry?.title === "string" ? display(entry.title) : "引用评论材料",
        text: typeof entry?.full_text === "string" ? display(entry.full_text) : display(value),
        source: typeof entry?.url === "string" ? display(entry.url) : null, provenance: field.provenance.map(display) };
    })));
}

/** Read-only owner projection; it carries no resource-management or raw-path API. */
export function createMultimediaResourceDetails(options: {
  isCurrent(): boolean;
  lookupLocal(ref: ResourceRef): Promise<ResourceManagerResourceInfo>;
  runtime?: ResourceManagerRuntimePort;
}): MultimediaResourceDetailsPort {
  const runtime = options.runtime ?? resourceManagerRuntime;
  const requireCurrent = (signal: AbortSignal) => { signal.throwIfAborted(); if (!options.isCurrent()) throw new Error("multimedia.owner_changed"); };
  return Object.freeze<MultimediaResourceDetailsPort>({
    async load(resource, signal) {
      requireCurrent(signal);
      const ref = { ...resource.ref };
      if (ref.kind === "preview") throw new Error("临时文件没有正式资源凭证");
      if (ref.kind === "external") {
        const id = Number(ref.resourceId);
        if (!Number.isSafeInteger(id) || id <= 0 || String(id) !== ref.resourceId) throw new Error("multimedia.resource_detail_reference_invalid");
        const { entry } = await runtime.externalV2GetDetail({ module_id: ref.providerId, module_resource_id: id });
        requireCurrent(signal);
        if (entry.module_id !== ref.providerId || String(entry.module_resource_id) !== ref.resourceId || entry.content_is_preview) throw new Error("multimedia.resource_detail_reference_changed");
        return { ref, sourceRevision: resource.revision, metadataRevision: `external:${entry.row_revision}`,
          source: "外部资源资料", updatedAt: entry.updated_at_unix_ms, canReveal: false, commentsError: null,
          fields: [{ key: "资源资料", stage: "external", values: [display({ name: entry.user_display_name ?? entry.mechanical_name,
            author: entry.effective_content.author, description: entry.effective_content.description, source_fields: entry.source_fields })], provenance: [] }],
          comments: entry.effective_content.comments ? [{ id: `manual:${entry.row_revision}`, kind: "manual" as const,
            title: "人工评论", text: display(entry.effective_content.comments), source: null, provenance: [] }] : [] };
      }
      const catalog = await options.lookupLocal(ref);
      requireCurrent(signal);
      const detail = await runtime.getLocalDetail({ entry_id: catalog.entry_id });
      requireCurrent(signal);
      if (String(detail.resource.resource_id) !== ref.resourceId || !detail.resource.items.some(item => item.item_id === ref.itemId)) throw new Error("multimedia.resource_detail_reference_changed");
      const index = await runtime.readIndex({ resource_id: detail.resource.resource_id, item_id: ref.itemId, stage_filter: null, view_mode: "current_projection" });
      requireCurrent(signal);
      if (String(index.resource_id) !== ref.resourceId || index.item_id !== ref.itemId) throw new Error("multimedia.resource_detail_reference_changed");
      let comments: ResourceCommentMaterial[] = [], commentsError: string | null = null, stage2: ResourceIndexViewSection[] = [];
      try {
        const result = await runtime.loadStage2Detail({ entry_id: detail.resource.entry_id, item_id: ref.itemId });
        requireCurrent(signal);
        stage2 = result.stage2_sections.filter(section => section.item_id === ref.itemId);
        comments = commentMaterials(stage2);
      } catch {
        requireCurrent(signal);
        commentsError = "引用评论材料未能读取，请刷新重试";
      }
      const sections = [...index.sections.filter(section => section.item_id === ref.itemId && !stage2.some(full => full.record_id === section.record_id)), ...stage2];
      const projectedFields = fields(sections);
      if (comments.length > 500 || JSON.stringify([projectedFields, comments]).length > 2_097_152) throw new Error("multimedia.resource_detail_projection_limit");
      return { ref, sourceRevision: resource.revision,
        metadataRevision: `local:${detail.resource.record_revision}:${detail.resource.credential_revision}:${detail.resource.index_document_revision ?? "unknown"}`,
        source: "本地资源凭证", updatedAt: detail.resource.credential_updated_at_unix_ms,
        fields: projectedFields, comments, commentsError, canReveal: true };
    },
    async reveal(resource, mode, signal) {
      requireCurrent(signal);
      if (resource.ref.kind !== "local") throw new Error("此来源没有本机位置");
      const found = await options.lookupLocal(resource.ref);
      requireCurrent(signal);
      if (!found.items.some(item => resource.ref.kind === "local" && item.item_id === resource.ref.itemId) ||
        resourceKey(resource.ref) !== resourceKey({ kind: "local", resourceId: String(found.resource_id), itemId: resource.ref.itemId })) throw new Error("multimedia.resource_detail_reference_changed");
      await runtime.revealLogicTarget({ resource_id: found.resource_id, item_id: resource.ref.itemId, mode });
      requireCurrent(signal);
    },
  });
}
