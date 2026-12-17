export type WorkbenchConversationLink = Readonly<{ workspace: string; project: string; conversation: string; agent: string }>
  | Readonly<{ shortId: string; conversation: string }>;
export const WORKBENCH_LINK_LIMIT = 4096;
const legacyShape = /^yichen:\/\/workbench\/([A-Za-z0-9._~%\-]+)\/([a-f0-9]{32})\/([a-f0-9]{32})\?agent_uid=([a-f0-9]{32})$/u;
const shortShape = /^yichen:\/\/wb\/([A-Za-z0-9_-]{21}[AQgw])\.[A-Za-z0-9_-]{16}$/u;
const shortIdShape = /^[A-Za-z0-9_-]{21}[AQgw]$/u;

function segment(value: string) {
  return encodeURIComponent(value).replace(/[!'()*]/gu, char => "%" + char.charCodeAt(0).toString(16).toUpperCase());
}

export function looksLikeWorkbenchConversationLink(text: string): boolean {
  return /^yichen:\/\/(?:workbench|wb)(?=\/|[?#]|$)/iu.test(text);
}

export function workbenchConversationId(shortId: string): string | null {
  if (shortId.length !== 22 || !shortIdShape.test(shortId)) return null;
  return Array.from(atob(shortId.replace(/-/gu, "+").replace(/_/gu, "/") + "=="),
    (byte) => byte.charCodeAt(0).toString(16).padStart(2, "0")).join("");
}

export function parseWorkbenchConversationLink(text: string): WorkbenchConversationLink | null {
  if (text.length > WORKBENCH_LINK_LIMIT) return null;
  const short = shortShape.exec(text);
  if (short !== null && short[0] === text) return { shortId: short[1]!, conversation: workbenchConversationId(short[1]!)! };
  const hit = legacyShape.exec(text);
  if (hit === null || hit[0] !== text) return null;
  try {
    const workspace = decodeURIComponent(hit[1]!);
    if (/[\u0000-\u001f\u007f]/u.test(workspace) || segment(workspace) !== hit[1]) return null;
    return { workspace, project: hit[2]!, conversation: hit[3]!, agent: hit[4]! };
  } catch { return null; }
}
