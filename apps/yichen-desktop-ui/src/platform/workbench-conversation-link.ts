import type { InteractiveSession } from "./interactive-conversation-runtime.js";

export type WorkbenchConversationLink = Readonly<{ workspace: string; project: string; conversation: string; agent: string }>;
const shape = /^yichen:\/\/workbench\/([A-Za-z0-9._~%\-]+)\/([a-f0-9]{32})\/([a-f0-9]{32})\?agent_uid=([a-f0-9]{32})$/u;

function segment(value: string) {
  return encodeURIComponent(value).replace(/[!'()*]/gu, char => "%" + char.charCodeAt(0).toString(16).toUpperCase());
}

export function workbenchConversationLink(session: InteractiveSession, agent: string): string {
  const url = "yichen://workbench/" + segment(session.session.source_workspace_id) + "/" +
    session.project_id + "/" + session.session.conversation_id + "?agent_uid=" + agent;
  if (!parseWorkbenchConversationLink(url)) throw new Error("invalid_workbench_conversation_reference");
  return url;
}

export function parseWorkbenchConversationLink(text: string): WorkbenchConversationLink | null {
  const hit = shape.exec(text);
  if (!hit) return null;
  try {
    const workspace = decodeURIComponent(hit[1]!);
    if (/[\u0000-\u001f\u007f]/u.test(workspace) || segment(workspace) !== hit[1]) return null;
    return { workspace, project: hit[2]!, conversation: hit[3]!, agent: hit[4]! };
  } catch { return null; }
}
