import { invoke } from "@tauri-apps/api/core";
import { conversationWebAddress } from "./conversation-desktop-targets.js";

export type BeichenCitationRequest = Readonly<{
  workspace_id: string;
  session_id: string;
  request_id: string;
  text_sha256: string;
}>;

const encoder = new TextEncoder();
const sourcePattern = /^web-source:[0-9a-f]{64}$/u;
let citationReadTail = Promise.resolve();

// Normal desktop sends and interaction responses both use this request namespace.
export function isNativeBeichenCitationRequestId(requestId: string): boolean {
  return requestId.length === 29 && /^conversation-[0-9a-f]{16}$/u.test(requestId);
}

export async function beichenCitationTextDigest(text: string): Promise<string> {
  const bytes = await globalThis.crypto.subtle.digest("SHA-256", encoder.encode(text));
  return Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function exactCitationUrl(value: string): boolean {
  if (!value.startsWith("https://") || value.length > 2_048 || /[?#]/u.test(value) ||
      encoder.encode(value).length > 2_048 || conversationWebAddress(value) !== value) return false;
  const { hostname, port } = new URL(value);
  const host = hostname.replace(/\.+$/u, "");
  return port === "" && host !== "localhost" && !host.endsWith(".localhost");
}

function checkedCitations(response: unknown): ReadonlyMap<string, string> {
  if (!record(response) || Object.keys(response).length !== 1 || !Array.isArray(response.citations) || response.citations.length > 16) {
    throw new Error("beichen.conversation_citations_invalid");
  }
  const sources = new Map<string, string>();
  for (const row of response.citations as unknown[]) {
    if (!record(row) || Object.keys(row).length !== 2 || typeof row.source_ref !== "string" ||
        row.source_ref.length !== 75 || !sourcePattern.test(row.source_ref) || sources.has(row.source_ref) ||
        typeof row.url !== "string" || !exactCitationUrl(row.url)) {
      throw new Error("beichen.conversation_citations_invalid");
    }
    sources.set(row.source_ref, row.url);
  }
  return sources;
}

export function readNativeBeichenCitations(request: BeichenCitationRequest,
  isCurrent: () => boolean): Promise<ReadonlyMap<string, string> | null> {
  // Native session admission has one slot. Initial history reads and clicks share it.
  const result = citationReadTail.then(async () => {
    if (!isCurrent()) return null;
    return checkedCitations(await invoke<unknown>("beichen_conversation_citations", { request }));
  });
  citationReadTail = result.then(() => undefined, () => undefined);
  return result;
}
