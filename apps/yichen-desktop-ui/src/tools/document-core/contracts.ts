// Version-one native document data. Layout pages are derived from the continuous flow.
export type Json =
  | null
  | boolean
  | number
  | string
  | Json[]
  | { [key: string]: Json };
export interface ElementData {
  value: string;
  type?: string;
  id?: string;
  extension?: unknown;
  [key: string]: unknown;
}
export interface FlowData {
  header: ElementData[];
  main: ElementData[];
  footer: ElementData[];
}
export interface PageSpec {
  paper: "A4" | "A5" | "B5" | "Letter";
  landscape: boolean;
  margins: [number, number, number, number];
}
export type SurfaceKind = "paged" | "canvas";
export type LeafAnchor =
  | { kind: "text"; id: string; quote: string; nodeId?: string }
  | { kind: "marker"; elementId: string; nodeId?: string }
  | { kind: "object"; elementId: string; nodeId?: string };
export interface LeafReferenceLocation {
  id: string;
  sourceFlowId: string;
  anchor: LeafAnchor;
  createdAt?: string;
}
export interface LeafDocument {
  id: string;
  title: string;
  kind?: SurfaceKind;
  // Legacy first-reference fields. An explicit references array is authoritative.
  parentFlowId: string;
  anchorElementId: string;
  anchor?: LeafAnchor;
  references?: LeafReferenceLocation[];
  page: PageSpec;
  content: FlowData;
  canvas?: CanvasData;
  pageUnit?: PageUnit;
  createdAt?: string;
  updatedAt?: string;
  resolved?: boolean;
}
export interface PageUnit {
  version: 1;
  name: string;
  sourceId?: string;
  pages: FlowData[];
}
export interface CanvasNode {
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
  content: ElementData;
}
export interface CanvasData {
  version: 1;
  templateId: "official.infinite-canvas";
  nodes: CanvasNode[];
}
export interface DocumentNote {
  id: string;
  kind: "journal" | "comment" | "annotation";
  text: string;
  createdAt: string;
  updatedAt: string;
  flowId: string;
  anchor?: { id: string; quote: string };
  resolved?: boolean;
}
export interface NotebookAsset {
  id: string;
  mediaType: string;
  encoding: "base64";
  data: string;
  byteLength: number;
  filename?: string;
  [key: string]: unknown;
}
export interface NotebookDocument {
  kind?: SurfaceKind;
  id: string;
  title: string;
  revision: number;
  updatedAt: string;
  page: PageSpec;
  content: FlowData;
  leaves: LeafDocument[];
  notes?: DocumentNote[];
  pageUnit?: PageUnit;
  canvas?: CanvasData;
  templateStamp?: { sourceId: string; name: string; createdAt: string };
  // Bytes are embedded and inert. Assets never grant access to a source path.
  assets?: NotebookAsset[];
  extensions?: Record<string, Json>;
}
/** @deprecated Use NotebookDocument. This alias does not identify a lab format. */
export type LabDocument = NotebookDocument;
export type DocumentSurface = NotebookDocument | LeafDocument;
export interface PageTemplate {
  id: string;
  name: string;
  page: PageSpec;
  content: FlowData;
  createdAt: string;
  unit?: PageUnit;
}
export interface NativeSnapshot {
  format: "yichen-notebook";
  version: 1;
  documentVersion: 1;
  document: NotebookDocument;
  [key: string]: unknown;
}
export interface ExperimentalSnapshot {
  format: "yichen-notebook-review";
  version: 2;
  engine: "canvas-editor@1.0.5";
  document: NotebookDocument;
}
export interface EditorStatus {
  pages: number;
  pageIndex: number;
  selectionText: string;
  bold?: boolean;
  italic?: boolean;
  underline?: boolean;
  size?: number;
  font?: string;
  heading?: string | null;
  rowSpacing?: number;
  strikeout?: boolean;
  color?: string | null;
  highlight?: string | null;
  align?: string | null;
  listType?: string | null;
  inTable?: boolean;
  selectedElement?: ElementData;
}
export const paperSizes = {
  A4: [210, 297],
  A5: [148, 210],
  B5: [176, 250],
  Letter: [215.9, 279.4],
} as const;
export const defaultPage = (): PageSpec => ({
  paper: "A4",
  landscape: false,
  margins: [22, 22, 22, 22],
});
export const emptyFlow = (): FlowData => ({
  header: [],
  main: [{ value: "" }],
  footer: [],
});
export const clone = <T>(value: T): T => structuredClone(value);
export const uid = (prefix = "id"): string =>
  `${prefix}_${crypto.randomUUID()}`;
