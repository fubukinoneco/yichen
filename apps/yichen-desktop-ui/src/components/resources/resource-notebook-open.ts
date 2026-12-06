export type ReadonlyResourceTextSource = Readonly<{
  kind: "artifact" | "field";
  sourceKey: string;
  title: string;
  value: string;
  mimeType?: string;
}>;

export type ReadonlyNotebookSourceInput = Readonly<{
  kind: "artifact" | "field";
  source_key: string;
  display_name: string;
  text: string;
  mime_type: string;
  presentation: "read";
}>;

export async function readonlyResourceNotebookInput(
  source: ReadonlyResourceTextSource,
): Promise<ReadonlyNotebookSourceInput> {
  const digest = await globalThis.crypto.subtle.digest("SHA-256", new TextEncoder().encode(source.value));
  const revision = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
  // A field/artifact is an immutable reading snapshot, never a guessed file.
  return {
    kind: source.kind,
    source_key: `${source.kind}:${source.sourceKey}:${revision}`,
    display_name: source.title,
    text: source.value,
    mime_type: source.mimeType ?? "text/plain",
    presentation: "read",
  };
}

export async function openReadonlyResourceText(source: ReadonlyResourceTextSource): Promise<void> {
  const input = await readonlyResourceNotebookInput(source);
  const { openNotebookSource } = await import("../../modules/notebook/host-ports.js");
  await openNotebookSource(input);
}
