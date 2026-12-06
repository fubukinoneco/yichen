import type { ResourceInfo, ResourceRef } from "./contracts.js";

export interface ResourceDetailField { key: string; stage: string; definition?: string; values: ReadonlyArray<string>; provenance: ReadonlyArray<string>; }
export interface ResourceCommentMaterial {
  id: string;
  kind: "reference" | "manual";
  title: string;
  text: string;
  source: string | null;
  provenance: ReadonlyArray<string>;
}
export interface MultimediaResourceDetail {
  ref: ResourceRef;
  sourceRevision: string;
  metadataRevision: string;
  source: string;
  updatedAt: number | null;
  fields: ReadonlyArray<ResourceDetailField>;
  comments: ReadonlyArray<ResourceCommentMaterial>;
  commentsError: string | null;
  canReveal: boolean;
}
export interface MultimediaResourceDetailsPort {
  load(resource: ResourceInfo, signal: AbortSignal): Promise<MultimediaResourceDetail>;
  reveal(resource: ResourceInfo, mode: "open_directory" | "select_target", signal: AbortSignal): Promise<void>;
}
