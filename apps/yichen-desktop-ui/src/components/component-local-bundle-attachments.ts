export type LocalComponentAttachment = Readonly<{
  surface_ref: string;
  surface_session_id: string;
  binding_id: string;
  binding_revision: number;
  renderer_id: string;
  viewport_style_id: string;
  bounds: Readonly<{ x: number; y: number; width: number; height: number }>;
  visible: boolean;
}>;
export type LocalComponentAttachmentSnapshot = Readonly<{
  kind: "local_component_attachments";
  revision: number;
  attachments: readonly LocalComponentAttachment[];
}>;
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const exact = (value: unknown, keys: readonly string[]): value is Record<string, unknown> =>
  record(value) && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
const ref = (value: unknown): value is string => typeof value === "string" && /^[A-Za-z0-9_.:+-]{1,192}$/u.test(value);
const revision = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 1;

/** Validate the complete native snapshot before changing any display. No grants are inferred. */
export function readLocalComponentAttachments(value: unknown, rendererIds: ReadonlySet<string>): LocalComponentAttachmentSnapshot {
  const invalid = () => { throw new Error("component.local_bundle.attachments_invalid"); };
  if (!exact(value, ["kind", "revision", "attachments"]) || value.kind !== "local_component_attachments"
    || !revision(value.revision) || !Array.isArray(value.attachments) || value.attachments.length > 32) return invalid();
  const surfaces = new Set<string>();
  const attachments = value.attachments.map((item: unknown) => {
    if (!exact(item, ["surface_ref", "surface_session_id", "binding_id", "binding_revision", "renderer_id", "viewport_style_id", "bounds", "visible"])
      || !ref(item.surface_ref) || surfaces.has(item.surface_ref) || !ref(item.surface_session_id) || !ref(item.binding_id)
      || !revision(item.binding_revision) || !ref(item.renderer_id) || !rendererIds.has(item.renderer_id)
      || !ref(item.viewport_style_id) || typeof item.visible !== "boolean"
      || !exact(item.bounds, ["x", "y", "width", "height"])) return invalid();
    const bounds = item.bounds;
    if (Object.entries(bounds).some(([key, n]) => typeof n !== "number" || !Number.isFinite(n) || n > 32768
      || (key === "x" || key === "y" ? n < 0 : n <= 0))) return invalid();
    surfaces.add(item.surface_ref);
    return Object.freeze({ ...item, bounds: Object.freeze({ ...bounds }) }) as LocalComponentAttachment;
  });
  return Object.freeze({ kind: "local_component_attachments", revision: value.revision, attachments: Object.freeze(attachments) });
}

export function localComponentAttachmentIdentity(attachment: LocalComponentAttachment): string {
  return JSON.stringify([attachment.surface_session_id, attachment.binding_id, attachment.binding_revision, attachment.renderer_id]);
}
