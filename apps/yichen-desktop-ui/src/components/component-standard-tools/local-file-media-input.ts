import type { LocalFileMediaSeed } from "../component-authoring-api.js";

const OPAQUE_REFERENCE = /^[0-9a-f]{64}$/iu;

// Shape validation does not establish browse identity or authorization; native does that at open.
export function captureLocalFileMediaSeed(
  seed: LocalFileMediaSeed,
  expectedKind?: LocalFileMediaSeed["kind"],
): LocalFileMediaSeed | null {
  if (typeof seed !== "object" || seed === null) return null;
  const view = seed.view;
  if (typeof view !== "object" || view === null ||
      typeof view.view_ref !== "string" || !OPAQUE_REFERENCE.test(view.view_ref) ||
      !Number.isSafeInteger(view.page_generation) || view.page_generation <= 0 ||
      typeof seed.entry_ref !== "string" || !OPAQUE_REFERENCE.test(seed.entry_ref) ||
      typeof seed.expected_revision !== "string" || !OPAQUE_REFERENCE.test(seed.expected_revision) ||
      (seed.kind !== "audio" && seed.kind !== "video") ||
      (expectedKind !== undefined && seed.kind !== expectedKind)) return null;
  return Object.freeze({
    view: Object.freeze({ view_ref: view.view_ref, page_generation: view.page_generation }),
    entry_ref: seed.entry_ref,
    expected_revision: seed.expected_revision,
    kind: seed.kind,
  });
}
