import {
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
} from "../../../platform/resource-index-workspace-runtime.js";
import { type DatabaseTarget, databaseReply } from "./database-data.js";

export const slicePageSizes = [5, 10, 20, 50] as const;
export type SlicePageSize = (typeof slicePageSizes)[number];
export type SlicePublication = Readonly<{
  method: string;
  published_at: number;
  method_label?: string;
}>;
type SliceField = Readonly<{
  key: string;
  label: string;
  description?: string;
  kind?: string;
  count?: number | null;
}>;
type SliceShortfall = Readonly<{
  expected: number;
  actual: number;
  reason: string;
}>;
export type SliceMethod = Readonly<{
  id: string;
  label: string;
  description?: string;
  fields: readonly SliceField[];
}>;

const unavailableStatuses = [
  "unpublished",
  "source_changed",
  "unavailable",
  "publication_changed",
] as const;
export type SliceUnavailable = (typeof unavailableStatuses)[number];
type UnavailableReply = Readonly<{ status: SliceUnavailable }>;

type Locator = Readonly<{
  unit_id: string;
  source_label: string;
  block_in_unit: number;
}>;
export type PublishedSlice = Readonly<{
  slice_id: string;
  title: string;
  hierarchy: readonly string[];
  summary: string;
  tags: readonly string[];
  attributes: Readonly<Record<string, string | readonly string[]>>;
  attribute_shortfalls?: Readonly<Record<string, SliceShortfall>>;
  start_block: number | null;
  end_block_exclusive: number | null;
  start_char_offset?: number;
  end_char_offset_exclusive?: number;
  part?: number;
  parts?: number;
  unit_range: Readonly<{ start: Locator; end: Locator }> | null;
  text_chars: number;
  image_count: number;
}>;

type SliceWindow = Readonly<{
  status: "ready";
  method: string;
  publication_ref: string;
  total: number;
  offset: number;
  previous_offset: number | null;
  next_offset: number | null;
}>;
export type SlicePage = SliceWindow &
  Readonly<{ slices: readonly PublishedSlice[]; method_profile?: SliceMethod }>;
export type SlicePageQuery = DatabaseTarget &
  Readonly<{
    method: string;
    limit: SlicePageSize;
    offset: number;
    publication_ref?: string;
    query?: string;
    slice_id?: string;
  }>;

export type SliceImage = Readonly<{
  block: number;
  after_text_parts: number;
  alt: string;
  role: string;
  text_char_offset?: number;
  unit_id?: string;
  source_label?: string;
  block_in_unit?: number;
}>;
export type SliceContentKind = "text" | "images";
export type SliceContentPage = SliceWindow &
  (
    | Readonly<{ kind: "text"; text: string }>
    | Readonly<{ kind: "images"; images: readonly SliceImage[] }>
  );
export type SliceContentQuery = DatabaseTarget &
  Readonly<{
    method: string;
    publication_ref: string;
    slice_id: string;
    kind: SliceContentKind;
    offset: number;
  }>;
export type SliceImageQuery = Omit<SliceContentQuery, "kind" | "offset"> &
  Readonly<{ image_index: number }>;
export type SliceImageResult =
  | Readonly<{ status: "ready"; blob: Blob }>
  | UnavailableReply;

function counter(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function strings(value: unknown): value is readonly string[] {
  return (
    Array.isArray(value) && value.every((entry) => typeof entry === "string")
  );
}

function locator(value: unknown): value is Locator {
  return (
    isRecord(value) &&
    typeof value.unit_id === "string" &&
    typeof value.source_label === "string" &&
    counter(value.block_in_unit) &&
    value.block_in_unit > 0
  );
}

function methodProfile(value: unknown, id: string): value is SliceMethod {
  return (
    isRecord(value) &&
    value.id === id &&
    typeof value.label === "string" &&
    value.label.length > 0 &&
    (value.description === undefined ||
      typeof value.description === "string") &&
    Array.isArray(value.fields) &&
    value.fields.every(
      (field) =>
        isRecord(field) &&
        typeof field.key === "string" &&
        typeof field.label === "string" &&
        (field.description === undefined ||
          typeof field.description === "string") &&
        (field.kind === undefined || typeof field.kind === "string") &&
        (field.count == null || counter(field.count)),
    )
  );
}

function shortfall(value: unknown): value is SliceShortfall {
  return (
    isRecord(value) &&
    counter(value.expected) &&
    counter(value.actual) &&
    value.actual < value.expected &&
    typeof value.reason === "string"
  );
}

function slice(value: unknown): value is PublishedSlice {
  return (
    isRecord(value) &&
    typeof value.slice_id === "string" &&
    typeof value.title === "string" &&
    typeof value.summary === "string" &&
    strings(value.hierarchy) &&
    strings(value.tags) &&
    isRecord(value.attributes) &&
    Object.values(value.attributes).every(
      (entry) => typeof entry === "string" || strings(entry),
    ) &&
    (value.attribute_shortfalls === undefined ||
      (isRecord(value.attribute_shortfalls) &&
        Object.values(value.attribute_shortfalls).every(shortfall))) &&
    (value.start_block === null || counter(value.start_block)) &&
    (value.end_block_exclusive === null ||
      counter(value.end_block_exclusive)) &&
    (value.start_char_offset === undefined ||
      counter(value.start_char_offset)) &&
    (value.end_char_offset_exclusive === undefined ||
      counter(value.end_char_offset_exclusive)) &&
    (value.part === undefined || counter(value.part)) &&
    (value.parts === undefined || counter(value.parts)) &&
    (value.unit_range === null ||
      (isRecord(value.unit_range) &&
        locator(value.unit_range.start) &&
        locator(value.unit_range.end))) &&
    counter(value.text_chars) &&
    counter(value.image_count)
  );
}

function image(value: unknown): value is SliceImage {
  return (
    isRecord(value) &&
    counter(value.block) &&
    counter(value.after_text_parts) &&
    typeof value.alt === "string" &&
    typeof value.role === "string" &&
    (value.text_char_offset === undefined || counter(value.text_char_offset)) &&
    (value.unit_id === undefined || typeof value.unit_id === "string") &&
    (value.source_label === undefined ||
      typeof value.source_label === "string") &&
    (value.block_in_unit === undefined || counter(value.block_in_unit))
  );
}

function unavailable(value: unknown): value is SliceUnavailable {
  return unavailableStatuses.some((status) => value === status);
}

function matchesWindow(
  value: Record<string, unknown>,
  query: SlicePageQuery | SliceContentQuery,
  size: number,
): value is Record<string, unknown> & SliceWindow {
  const end = query.offset + size;
  return (
    value.status === "ready" &&
    value.method === query.method &&
    value.offset === query.offset &&
    typeof value.publication_ref === "string" &&
    value.publication_ref.length > 0 &&
    (query.publication_ref === undefined ||
      value.publication_ref === query.publication_ref) &&
    counter(value.total) &&
    end <= value.total &&
    (size > 0 || (query.offset === 0 && value.total === 0)) &&
    (query.offset === 0
      ? value.previous_offset === null
      : counter(value.previous_offset) &&
        value.previous_offset < query.offset) &&
    value.next_offset === (end < value.total ? end : null)
  );
}

export async function readSlicePage(
  query: SlicePageQuery,
): Promise<SlicePage | UnavailableReply> {
  const value = await databaseReply<Record<string, unknown>>(
    "database_slices",
    query,
  );
  if (unavailable(value.status)) return { status: value.status };
  const profile = value.method_profile;
  if (
    Array.isArray(value.slices) &&
    value.slices.length <= query.limit &&
    value.slices.every(slice) &&
    (query.slice_id === undefined ||
      (value.slices.length <= 1 &&
        value.slices.every((row) => row.slice_id === query.slice_id))) &&
    (profile === undefined || methodProfile(profile, query.method)) &&
    matchesWindow(value, query, value.slices.length)
  ) {
    return {
      ...value,
      slices: value.slices as PublishedSlice[],
      ...(profile !== undefined ? { method_profile: profile } : {}),
    };
  }
  throw new IndexWorkspaceError(invalidWorkspaceResponse);
}

export async function readSliceContent(
  query: SliceContentQuery,
  expectedTotal?: number,
): Promise<SliceContentPage | UnavailableReply> {
  const value = await databaseReply<Record<string, unknown>>(
    "database_slice_content",
    query,
  );
  if (unavailable(value.status)) return { status: value.status };
  if (
    value.slice_id === query.slice_id &&
    value.kind === query.kind &&
    (expectedTotal === undefined || value.total === expectedTotal)
  ) {
    if (
      query.kind === "text" &&
      typeof value.text === "string" &&
      matchesWindow(value, query, Array.from(value.text).length)
    ) {
      return { ...value, kind: "text", text: value.text as string };
    }
    if (
      query.kind === "images" &&
      Array.isArray(value.images) &&
      value.images.every(image) &&
      matchesWindow(value, query, value.images.length)
    ) {
      return { ...value, kind: "images", images: value.images as SliceImage[] };
    }
  }
  throw new IndexWorkspaceError(invalidWorkspaceResponse);
}

const bitmapTypes = new Set([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);
const maxImageBytes = 32 * 1024 * 1024;
const imagePageBytes = 256 * 1024;

function sameImagePosition(loaded: unknown, expected: SliceImage) {
  return (
    image(loaded) &&
    loaded.block === expected.block &&
    loaded.after_text_parts === expected.after_text_parts &&
    loaded.alt === expected.alt &&
    loaded.role === expected.role &&
    loaded.text_char_offset === expected.text_char_offset &&
    (expected.unit_id === undefined || loaded.unit_id === expected.unit_id) &&
    (expected.source_label === undefined ||
      loaded.source_label === expected.source_label) &&
    (expected.block_in_unit === undefined ||
      loaded.block_in_unit === expected.block_in_unit)
  );
}

export async function readSliceImage(
  query: SliceImageQuery,
  expected: SliceImage,
  signal: AbortSignal,
): Promise<SliceImageResult> {
  let offset = 0;
  let imageBytes: Uint8Array<ArrayBuffer> | null = null;
  let hash = "";
  let mime = "";
  const invalid = () => new IndexWorkspaceError(invalidWorkspaceResponse);
  for (;;) {
    signal.throwIfAborted();
    const value = await databaseReply<Record<string, unknown>>(
      "database_slice_image",
      { ...query, offset },
    );
    signal.throwIfAborted();
    if (unavailable(value.status)) return { status: value.status };
    const {
      method,
      publication_ref,
      slice_id,
      image_index,
      mime_type,
      data_base64,
      sha256,
      total_bytes,
      next_offset,
    } = value;
    if (
      value.status !== "ready" ||
      method !== query.method ||
      publication_ref !== query.publication_ref ||
      slice_id !== query.slice_id ||
      image_index !== query.image_index ||
      value.offset !== offset ||
      (value.image !== undefined &&
        !sameImagePosition(value.image, expected)) ||
      typeof mime_type !== "string" ||
      !bitmapTypes.has(mime_type) ||
      typeof sha256 !== "string" ||
      !/^[0-9a-f]{64}$/.test(sha256) ||
      !counter(total_bytes) ||
      !total_bytes ||
      total_bytes > maxImageBytes ||
      (imageBytes !== null &&
        (total_bytes !== imageBytes.length ||
          hash !== sha256 ||
          mime !== mime_type)) ||
      typeof data_base64 !== "string" ||
      !data_base64 ||
      data_base64.length > Math.ceil(imagePageBytes / 3) * 4
    )
      throw invalid();
    let binary: string;
    try {
      binary = atob(data_base64);
    } catch {
      throw invalid();
    }
    const end = offset + binary.length;
    if (
      !binary.length ||
      binary.length > imagePageBytes ||
      end > total_bytes ||
      next_offset !== (end < total_bytes ? end : null)
    )
      throw invalid();
    if (!imageBytes) {
      imageBytes = new Uint8Array(total_bytes);
      hash = sha256;
      mime = mime_type;
    }
    for (let i = 0; i < binary.length; i += 1)
      imageBytes[offset + i] = binary.charCodeAt(i);
    if (next_offset === null) break;
    offset = end;
  }
  const actual = new Uint8Array(
    await crypto.subtle.digest("SHA-256", imageBytes),
  );
  signal.throwIfAborted();
  if (
    Array.from(actual, (byte) => byte.toString(16).padStart(2, "0")).join(
      "",
    ) !== hash
  )
    throw invalid();
  return { status: "ready", blob: new Blob([imageBytes], { type: mime }) };
}
