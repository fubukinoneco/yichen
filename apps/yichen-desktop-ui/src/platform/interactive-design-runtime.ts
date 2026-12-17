import { interactiveScopeOf, readSession, validInteractiveTitle, type InteractiveSession } from "./interactive-conversation-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type DesignFormat = "chat" | "docx" | "pptx";
export type DesignPage = Readonly<{ title: string; body: string }>;
export type DesignFileInfo = Readonly<{
  file_id: string;
  title: string;
  format: DesignFormat;
  revision: number;
  page_count: number;
  updated_at_ms: number;
}>;
export type DesignFile = DesignFileInfo & Readonly<{ pages: readonly DesignPage[] }>;
export type DesignEntry = Readonly<{
  session: InteractiveSession;
  active_file_id: string | null;
  files: readonly DesignFileInfo[];
}>;
export type DesignListPage = Readonly<{ entries: readonly DesignEntry[]; next_cursor: string | null }>;
export type DesignView = Readonly<{ entry: DesignEntry; file: DesignFile | null; unchanged: boolean }>;
export type DesignRuntime = Readonly<{
  list: (cursor?: string) => Promise<DesignListPage>;
  create: (title: string, mutationId: string) => Promise<DesignEntry>;
  view: (session: InteractiveSession, known?: DesignFileInfo) => Promise<DesignView>;
  select: (session: InteractiveSession, fileId: string) => Promise<DesignView>;
  listConversations: (anchor: InteractiveSession) => Promise<readonly InteractiveSession[]>;
  openConversation: (anchor: InteractiveSession, conversation: InteractiveSession) => Promise<InteractiveSession>;
  createConversation: (anchor: InteractiveSession, title: string, mutationId: string) => Promise<InteractiveSession>;
}>;

type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;
type FileVersion = Pick<DesignFileInfo, "file_id" | "revision">;
const designPageSize = 24;
export const designConversationLimit = 32;

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function id(value: unknown): value is string {
  return typeof value === "string" && value.length === 32 && /^[0-9a-f]{32}$/u.test(value);
}

function integerAtLeast(value: unknown, minimum: number): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= minimum;
}

function invalidRequest(): never {
  throw new DesktopRuntimeError("conversation.framework.request_invalid", "");
}

function invalidResponse(): never {
  throw new DesktopRuntimeError("conversation.framework.design_response_unconfirmed", "");
}

function readFileInfo(value: unknown): DesignFileInfo {
  if (!record(value) || !id(value.file_id) || typeof value.title !== "string" ||
      (value.format !== "chat" && value.format !== "docx" && value.format !== "pptx") ||
      !integerAtLeast(value.revision, 1) || !integerAtLeast(value.page_count, 1) ||
      !integerAtLeast(value.updated_at_ms, 0)) return invalidResponse();
  return { file_id: value.file_id, title: value.title, format: value.format, revision: value.revision,
    page_count: value.page_count, updated_at_ms: value.updated_at_ms };
}

function readPage(value: unknown): DesignPage {
  if (!record(value) || typeof value.title !== "string" || typeof value.body !== "string" ||
      (value.title.trim() === "" && value.body.trim() === "")) return invalidResponse();
  return { title: value.title, body: value.body };
}

function readDesignEntry(value: unknown): DesignEntry {
  if (!record(value) || !Array.isArray(value.files) ||
      (value.active_file_id !== null && !id(value.active_file_id))) return invalidResponse();
  const session = readSession(value.session);
  if (session.state !== "open" || !session.logical_project) return invalidResponse();
  const files = value.files.map(readFileInfo);
  const ids = new Set(files.map(({ file_id }) => file_id));
  if (ids.size !== files.length || (value.active_file_id === null ? ids.size !== 0 : !ids.has(value.active_file_id))) {
    return invalidResponse();
  }
  return { session, active_file_id: value.active_file_id, files };
}

function sameDesignProject(anchor: InteractiveSession, conversation: InteractiveSession) {
  return conversation.state === "open" && conversation.logical_project && conversation.project_id === anchor.project_id &&
    conversation.session.source_workspace_id === anchor.session.source_workspace_id;
}

function sameDesignSession(target: InteractiveSession, actual: InteractiveSession) {
  return sameDesignProject(target, actual) && actual.owner_epoch === target.owner_epoch &&
    actual.session.conversation_id === target.session.conversation_id;
}

function readDesignView(value: unknown, target: InteractiveSession, known?: FileVersion): DesignView {
  if (!record(value) || typeof value.unchanged !== "boolean") return invalidResponse();
  const entry = readDesignEntry(value.entry);
  if (!sameDesignSession(target, entry.session)) return invalidResponse();
  const active = entry.files.find(({ file_id }) => file_id === entry.active_file_id);
  if (!active) {
    if (value.file !== null || value.unchanged) return invalidResponse();
    return { entry, file: null, unchanged: false };
  }
  if (value.unchanged) {
    if (value.file !== null || known?.file_id !== active.file_id || known.revision !== active.revision) return invalidResponse();
    return { entry, file: null, unchanged: true };
  }
  if (!record(value.file) || !Array.isArray(value.file.pages)) return invalidResponse();
  const info = readFileInfo(value.file);
  if (info.file_id !== active.file_id || info.title !== active.title || info.format !== active.format ||
      info.revision !== active.revision || info.page_count !== active.page_count || info.updated_at_ms !== active.updated_at_ms ||
      value.file.pages.length !== active.page_count) return invalidResponse();
  return { entry, file: { ...info, pages: value.file.pages.map(readPage) }, unchanged: false };
}

export function designTarget(value: InteractiveSession): InteractiveSession {
  const session = readSession(value);
  return session.state === "open" && session.logical_project ? session : invalidRequest();
}

export function designScope(session: InteractiveSession) {
  return { ...interactiveScopeOf(session), owner_epoch: session.owner_epoch };
}

export function createInteractiveDesignRuntime(invoke: Invoke): DesignRuntime {
  return {
    async list(cursor) {
      if (cursor !== undefined && !id(cursor)) return invalidRequest();
      const value = await invoke("conversation_framework_design_list", "conversation.framework.design.list",
        cursor === undefined ? {} : { cursor });
      if (!record(value) || !Array.isArray(value.entries) || value.entries.length > designPageSize ||
          (value.next_cursor !== null && (!id(value.next_cursor) || value.next_cursor === cursor))) return invalidResponse();
      const entries = value.entries.map(readDesignEntry);
      if (new Set(entries.map(({ session }) => session.session.conversation_id)).size !== entries.length) return invalidResponse();
      return { entries, next_cursor: value.next_cursor };
    },
    async create(title, mutationId) {
      if (typeof title !== "string" || !validInteractiveTitle(title) || !id(mutationId)) return invalidRequest();
      const value = await invoke("conversation_framework_design_create", "conversation.framework.design.create",
        { title: title.trim(), mutation_id: mutationId });
      return record(value) ? readDesignEntry(value.entry) : invalidResponse();
    },
    async view(session, known) {
      const target = designTarget(session);
      const version = known === undefined ? undefined : { file_id: known.file_id, revision: known.revision };
      if (version && (!id(version.file_id) || !integerAtLeast(version.revision, 1))) return invalidRequest();
      const value = await invoke("conversation_framework_design_view", "conversation.framework.design.view", {
        ...designScope(target),
        ...(version ? { known_file_id: version.file_id, known_revision: version.revision } : {}),
      });
      return readDesignView(value, target, version);
    },
    async select(session, fileId) {
      if (!id(fileId)) return invalidRequest();
      const target = designTarget(session);
      const value = await invoke("conversation_framework_design_select", "conversation.framework.design.select",
        { ...designScope(target), file_id: fileId });
      const view = readDesignView(value, target);
      return view.file?.file_id === fileId ? view : invalidResponse();
    },
    async listConversations(session) {
      const anchor = designTarget(session);
      const value = await invoke("conversation_framework_design_sessions_list", "conversation.framework.design.sessions.list", designScope(anchor));
      if (!record(value) || !Array.isArray(value.sessions) || value.sessions.length < 1 || value.sessions.length > designConversationLimit) {
        return invalidResponse();
      }
      const conversations = value.sessions.map(readSession);
      const first = conversations[0];
      if (first === undefined || !sameDesignSession(anchor, first) || conversations.some((item) => !sameDesignProject(anchor, item)) ||
          new Set(conversations.map((item) => item.session.conversation_id)).size !== conversations.length) return invalidResponse();
      return conversations;
    },
    async openConversation(session, conversation) {
      const anchor = designTarget(session);
      const target = designTarget(conversation);
      if (!sameDesignProject(anchor, target)) return invalidRequest();
      const actual = readSession(await invoke("conversation_framework_design_session", "conversation.framework.design.session", designScope(target)));
      return sameDesignSession(target, actual) ? actual : invalidResponse();
    },
    async createConversation(session, title, mutationId) {
      const anchor = designTarget(session);
      if (typeof title !== "string" || !validInteractiveTitle(title) || !id(mutationId)) return invalidRequest();
      const value = await invoke("conversation_framework_design_sessions_create", "conversation.framework.design.sessions.create", {
        ...designScope(anchor), title: title.trim(), mutation_id: mutationId,
      });
      const actual = record(value) ? readSession(value.session) : invalidResponse();
      return sameDesignProject(anchor, actual) && actual.session.conversation_id !== anchor.session.conversation_id &&
        actual.title === title.trim() ? actual : invalidResponse();
    },
  };
}

export const interactiveDesignRuntime = createInteractiveDesignRuntime(invokeDesktopCommand);
