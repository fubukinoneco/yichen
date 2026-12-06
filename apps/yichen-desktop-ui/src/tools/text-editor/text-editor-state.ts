import type {
  RevisionedWritePrecondition,
  TextEditorConfiguration,
  TextEditorContent,
  TextEditorSubmission,
} from "../../../../../.tmp/yichen-contracts/index.js";

export const textEditorContractVersion = 2;
const textEncoder = new TextEncoder();
const pendingSerializedRichDocuments = new WeakMap<
  Record<string, unknown>,
  Readonly<{ bytes: number; json: string }>
>();
const serializedContentStructureBytes =
  '{"format":'.length +
  ',"text":'.length +
  ',"rich_document":'.length +
  "}".length;
const textEditorFeatureOrder = [
  "selection",
  "undo_redo",
  "markdown_formatting",
  "rich_text_formatting",
  "inline_code",
  "link",
  "list",
  "code_block",
  "table",
  "media_image",
  "media_gif",
  "media_audio",
  "media_video",
] as const;

export function validateTextEditorConfiguration(
  configuration: TextEditorConfiguration,
): void {
  if (
    configuration.contract_version !== textEditorContractVersion ||
    configuration.editor_id.length === 0 ||
    configuration.editor_id.length > 128 ||
    /\s/.test(configuration.editor_id) ||
    !Number.isSafeInteger(configuration.max_content_bytes) ||
    configuration.max_content_bytes < 1 ||
    configuration.max_content_bytes > 33_554_432
  ) {
    throw new Error("invalid text editor configuration");
  }
  const features = configuration.enabled_features;
  if (
    new Set(features).size !== features.length ||
    [...features]
      .sort(
        (left, right) =>
          textEditorFeatureOrder.indexOf(left) -
          textEditorFeatureOrder.indexOf(right),
      )
      .some((feature, index) => feature !== features[index])
  ) {
    throw new Error("text editor features must be sorted and unique");
  }
  if (
    (configuration.format === "plain_text" &&
      features.some(
        (feature) => !["selection", "undo_redo"].includes(feature),
      )) ||
    (configuration.format === "markdown" &&
      features.some((feature) =>
        [
          "rich_text_formatting",
          "inline_code",
          "link",
          "list",
          "code_block",
          "table",
          "media_image",
          "media_gif",
          "media_audio",
          "media_video",
        ].includes(feature),
      )) ||
    (configuration.format === "rich_text" &&
      features.includes("markdown_formatting"))
  ) {
    throw new Error("text editor feature does not match format");
  }
}

export function validateTextEditorContent(
  configuration: TextEditorConfiguration,
  content: TextEditorContent,
): number {
  validateTextEditorConfiguration(configuration);
  if (content.format !== configuration.format || content.text.includes("\0")) {
    throw new Error("text editor content does not match configuration");
  }
  if (
    (content.format === "rich_text" && content.rich_document === null) ||
    (content.format !== "rich_text" && content.rich_document !== null)
  ) {
    throw new Error("text editor rich document does not match format");
  }
  const serializedBytes = serializedContentBytes(content);
  if (serializedBytes > configuration.max_content_bytes) {
    throw new Error("text editor content exceeds configured byte limit");
  }
  return serializedBytes;
}

export function createTextEditorSubmission(
  configuration: TextEditorConfiguration,
  content: TextEditorContent,
  writePrecondition: RevisionedWritePrecondition,
): TextEditorSubmission {
  if (configuration.read_only) {
    throw new Error("read-only text editor cannot submit");
  }
  validateTextEditorContent(configuration, content);
  return {
    contract_version: textEditorContractVersion,
    editor_id: configuration.editor_id,
    write_precondition: writePrecondition,
    content,
  };
}

export function serializedContentBytes(content: TextEditorContent): number {
  if (
    Object.keys(content).length !== 3 ||
    !Object.hasOwn(content, "format") ||
    !Object.hasOwn(content, "text") ||
    !Object.hasOwn(content, "rich_document")
  ) {
    return textEncoder.encode(JSON.stringify(content)).byteLength;
  }
  const textBytes = textEncoder.encode(JSON.stringify(content.text)).byteLength;
  let richDocumentBytes = "null".length;
  if (content.rich_document !== null) {
    const serialized = serializeRichDocument(content.rich_document);
    pendingSerializedRichDocuments.set(content.rich_document, serialized);
    richDocumentBytes = serialized.bytes;
  }
  return (
    serializedContentStructureBytes +
    textEncoder.encode(JSON.stringify(content.format)).byteLength +
    textBytes +
    richDocumentBytes
  );
}

export function serializeTextEditorRichDocument(
  richDocument: Record<string, unknown>,
): string {
  const pending = pendingSerializedRichDocuments.get(richDocument);
  if (pending !== undefined) {
    pendingSerializedRichDocuments.delete(richDocument);
    return pending.json;
  }
  return serializeRichDocument(richDocument).json;
}

function serializeRichDocument(
  richDocument: Record<string, unknown>,
): Readonly<{ bytes: number; json: string }> {
  const json = JSON.stringify(richDocument);
  return Object.freeze({
    bytes: textEncoder.encode(json).byteLength,
    json,
  });
}

export function wrapTextSelection(
  text: string,
  selectionStart: number,
  selectionEnd: number,
  prefix: string,
  suffix = prefix,
): Readonly<{ text: string; selectionStart: number; selectionEnd: number }> {
  const start = Math.max(0, Math.min(selectionStart, text.length));
  const end = Math.max(start, Math.min(selectionEnd, text.length));
  return {
    text: `${text.slice(0, start)}${prefix}${text.slice(start, end)}${suffix}${text.slice(end)}`,
    selectionStart: start + prefix.length,
    selectionEnd: end + prefix.length,
  };
}
