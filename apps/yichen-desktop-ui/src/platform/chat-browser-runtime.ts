import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  BrowserCloseRequest,
  BrowserNavigateRequest,
  BrowserRuntimeSnapshot,
  BrowserSurfaceActionResult,
  BrowserSurfaceReleaseRequest,
  BrowserSurfaceSyncRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { hasNativeBrowserRuntime, normalizeBrowserSurfaceOpacityPercent, type BrowserSurfaceRuntime } from "./browser-runtime.js";
import { conversationSessionKey, type ConversationSessionRef } from "./conversation-session-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type NativeChatBrowserSession = ConversationSessionRef & Readonly<{ authority: "native" }>;
export type ChatDocumentTarget =
  | Readonly<{ authority: "native" }>
  | Readonly<{ authority: "workbench"; project_id: string; conversation_id: string; owner_epoch: number }>;
export type ChatDocumentOffer = Readonly<{
  intent_id: string;
  status: "pending" | "opened" | "unavailable";
  display_name: string;
  browser_instance_id: string | null;
}>;
export type ChatPublicPageOffer = Readonly<{ id: string; origin: string }>;
type PageAction =
  | { action: "snapshot" | "close_page" }
  | { action: "create"; payload: { view_key: string; initial_url?: string } }
  | { action: "navigate"; payload: BrowserNavigateRequest }
  | { action: "close_tab"; payload: BrowserCloseRequest }
  | { action: "document_offers"; payload: ChatDocumentTarget }
  | { action: "open_document"; payload: { target: ChatDocumentTarget; intent_id: string } }
  | { action: "focus_document"; payload: BrowserCloseRequest }
  | { action: "keep_ready_page"; payload: BrowserCloseRequest }
  | { action: "public_page_offers"; payload: ChatDocumentTarget }
  | { action: "open_public_page_offer"; payload: { target: ChatDocumentTarget; intent_id: string } }
  | { action: "sync_surface"; payload: BrowserSurfaceSyncRequest }
  | { action: "release_surface"; payload: BrowserSurfaceReleaseRequest };

type Request =
  | { action: "open" }
  | { action: "open_native_conversation"; payload: { session: NativeChatBrowserSession } }
  | { action: "page"; payload: { page_id: string; action: PageAction } };

export type ChatBrowserProjection = Readonly<{
  kind: "projection";
  snapshot: BrowserRuntimeSnapshot;
  used: number;
  capacity: number;
  created_id: string | null;
  view_keys: Readonly<Record<string, string>>;
  document_tabs?: Readonly<Record<string, string>>;
  tool_page_ids?: readonly string[];
  retained_page_ids?: readonly string[];
}>;

type Response =
  | ChatBrowserProjection
  | { kind: "opened"; page_id: string }
  | { kind: "surface"; result: BrowserSurfaceActionResult }
  | { kind: "document_offers"; offers: unknown }
  | { kind: "public_page_offers"; offers: unknown }
  | { kind: "closed" };

const invokeChat = (request: Request) =>
  invokeDesktopCommand<Request, Response>("chat_browser_action", "browser.chat_action", request);

export interface ChatBrowserPageRuntime {
  readonly surface: BrowserSurfaceRuntime;
  projection(): Promise<ChatBrowserProjection>;
  create(viewKey: string, initialUrl?: string): Promise<ChatBrowserProjection>;
  documentOffers(target: ChatDocumentTarget): Promise<readonly ChatDocumentOffer[]>;
  openDocument(target: ChatDocumentTarget, intentId: string): Promise<ChatBrowserProjection>;
  focusDocument(id: string): Promise<void>;
  keepReadyPage(id: string): Promise<ChatBrowserProjection>;
  publicPageOffers(target: ChatDocumentTarget): Promise<readonly ChatPublicPageOffer[]>;
  openPublicPageOffer(target: ChatDocumentTarget, intentId: string): Promise<ChatBrowserProjection>;
  closeTab(id: string): Promise<ChatBrowserProjection>;
  closePage(): Promise<void>;
  subscribe(listener: (projection: ChatBrowserProjection) => void, failed?: (error: unknown) => void): Promise<UnlistenFn>;
  subscribeDocumentChanges(listener: () => void): Promise<UnlistenFn>;
  subscribePublicPageOffers(listener: () => void): Promise<UnlistenFn>;
}

const intentIdPattern = /^[a-f0-9]{32}$/u;
const tabIdPattern = /^chat-browser-document-[a-f0-9]{32}$/u;
const controlledTabIdPattern = /^chat-browser-workbench-[a-f0-9]{32}$/u;
export function parseChatPublicPageOffers(value: unknown): readonly ChatPublicPageOffer[] {
  if (!Array.isArray(value) || value.length > 5) throw new Error("Invalid public page offers");
  const seen = new Set<string>();
  return value.map((row: unknown) => {
    if (row === null || typeof row !== "object") throw new Error("Invalid public page offer");
    const { id, origin } = row as Record<string, unknown>;
    if (typeof id !== "string" || !intentIdPattern.test(id) || seen.has(id) || typeof origin !== "string"
        || origin.length > 320) throw new Error("Invalid public page offer");
    const url = new URL(origin);
    if (url.origin !== origin || !["https:", "http:"].includes(url.protocol)) throw new Error("Invalid public page origin");
    seen.add(id);
    return { id, origin };
  });
}
export function parseChatDocumentOffers(value: unknown): readonly ChatDocumentOffer[] {
  if (!Array.isArray(value) || value.length > 80) throw new Error("Invalid local document offers");
  const seen = new Set<string>();
  return value.map((row: unknown) => {
    if (row === null || typeof row !== "object") throw new Error("Invalid local document offer");
    const { intent_id, status, display_name, browser_instance_id } = row as Record<string, unknown>;
    if (typeof intent_id !== "string" || !intentIdPattern.test(intent_id) || seen.has(intent_id)
      || typeof display_name !== "string" || display_name.length > 133 || !/^[A-Za-z0-9_][A-Za-z0-9_.-]*\.html?$/iu.test(display_name)
      || (status !== "pending" && status !== "opened" && status !== "unavailable")
      || (status === "opened" ? typeof browser_instance_id !== "string" || !tabIdPattern.test(browser_instance_id)
        : browser_instance_id !== null)) throw new Error("Invalid local document offer");
    seen.add(intent_id);
    return { intent_id, status, display_name, browser_instance_id: browser_instance_id as string | null };
  });
}

export function createChatBrowserPageRuntime(nativeSession?: NativeChatBrowserSession): ChatBrowserPageRuntime {
  const session = nativeSession === undefined ? undefined : {
    authority: "native" as const, source_workspace_id: nativeSession.source_workspace_id, conversation_id: nativeSession.conversation_id,
  };
  const viewKey = session === undefined ? null : conversationSessionKey(session);
  let pageId: string | null = null;
  let ending = false;
  let tail = Promise.resolve();
  let refreshPending = false;
  let dirty = false;
  let eventSubscription: Promise<UnlistenFn> | null = null;
  const listeners = new Map<(projection: ChatBrowserProjection) => void, ((error: unknown) => void) | undefined>();
  const invalidations = new Set<() => void>();

  function enqueue<T>(operation: () => Promise<T>): Promise<T> {
    const result = tail.then(operation);
    tail = result.then(() => undefined, () => undefined);
    return result;
  }

  function call<K extends Response["kind"]>(
    action: PageAction,
    kind: K,
  ): Promise<Extract<Response, { kind: K }>> {
    if (ending) return Promise.reject(new Error("Chat browser page is closing"));
    return enqueue(async () => {
      if (!hasNativeBrowserRuntime()) throw new Error("Native browser unavailable");
      if (pageId === null) {
        const opened = await invokeChat(session === undefined ? { action: "open" } : { action: "open_native_conversation", payload: { session } });
        if (opened.kind !== "opened") throw new Error("Invalid chat browser page");
        pageId = opened.page_id;
      }
      let response: Response;
      try {
        response = await invokeChat({ action: "page", payload: { page_id: pageId, action } });
      } catch (cause) {
        if (session !== undefined && cause instanceof DesktopRuntimeError && cause.code === "browser.chat_page_not_found") pageId = null;
        throw cause;
      }
      if (response.kind !== kind) throw new Error("Invalid chat browser response");
      return response as Extract<Response, { kind: K }>;
    });
  }

  const projection = () => call({ action: "snapshot" }, "projection");
  const invalidate = () => {
    for (const listener of invalidations) listener();
    dirty = true;
    if (refreshPending || ending || listeners.size === 0) return;
    refreshPending = true;
    void (async () => {
      try {
        while (dirty && !ending && listeners.size > 0) {
          dirty = false;
          const snapshot = await projection();
          for (const listener of listeners.keys()) listener(snapshot);
        }
      } catch (error) {
        for (const failed of listeners.values()) failed?.(error);
      } finally {
        refreshPending = false;
      }
    })();
  };

  async function subscribe(listener: (snapshot: ChatBrowserProjection) => void, failed?: (error: unknown) => void): Promise<UnlistenFn> {
    if (!hasNativeBrowserRuntime() || ending) return () => undefined;
    listeners.set(listener, failed);
    const subscription = eventSubscription ??= listen("chat-browser:changed", invalidate);
    try {
      await subscription;
    } catch (error) {
      listeners.delete(listener);
      if (eventSubscription === subscription) eventSubscription = null;
      throw error;
    }
    invalidate();
    return () => {
      listeners.delete(listener);
      retireSubscription(subscription);
    };
  }
  function retireSubscription(subscription: Promise<UnlistenFn>) {
    if (listeners.size === 0 && invalidations.size === 0 && eventSubscription === subscription) {
      eventSubscription = null;
      void subscription.then((stop) => stop()).catch(() => undefined);
    }
  }

  return {
    projection,
    subscribe,
    async subscribeDocumentChanges(listener) {
      if (!hasNativeBrowserRuntime() || ending) return () => undefined;
      invalidations.add(listener);
      const subscription = eventSubscription ??= listen("chat-browser:changed", invalidate);
      try {
        await subscription;
      } catch (error) {
        invalidations.delete(listener);
        if (eventSubscription === subscription) eventSubscription = null;
        throw error;
      }
      listener();
      return () => {
        invalidations.delete(listener);
        retireSubscription(subscription);
      };
    },
    create: (view_key, initial_url) => viewKey !== null && view_key !== viewKey
      ? Promise.reject(new Error("Conversation browser scope mismatch"))
      : call({ action: "create", payload: { view_key, ...(initial_url === undefined ? {} : { initial_url }) } }, "projection"),
    documentOffers: async (target) => {
      if ((target.authority === "native") !== (session !== undefined)) throw new Error("Conversation browser scope mismatch");
      const response = await call({ action: "document_offers", payload: target }, "document_offers");
      return parseChatDocumentOffers(response.offers);
    },
    openDocument: (target, intent_id) => !intentIdPattern.test(intent_id) || (target.authority === "native") !== (session !== undefined)
      ? Promise.reject(new Error("Invalid local document offer"))
      : call({ action: "open_document", payload: { target, intent_id } }, "projection"),
    focusDocument: async (browser_instance_id) => {
      if (!tabIdPattern.test(browser_instance_id)) throw new Error("Invalid local document tab");
      await call({ action: "focus_document", payload: { browser_instance_id } }, "projection");
    },
    keepReadyPage: (browser_instance_id) => !controlledTabIdPattern.test(browser_instance_id)
      ? Promise.reject(new Error("Invalid tool browser tab"))
      : call({ action: "keep_ready_page", payload: { browser_instance_id } }, "projection"),
    publicPageOffers: async (target) => {
      if ((target.authority === "native") !== (session !== undefined)) throw new Error("Conversation browser scope mismatch");
      const response = await call({ action: "public_page_offers", payload: target }, "public_page_offers");
      return parseChatPublicPageOffers(response.offers);
    },
    openPublicPageOffer: (target, intent_id) => !intentIdPattern.test(intent_id) || (target.authority === "native") !== (session !== undefined)
      ? Promise.reject(new Error("Invalid public page offer"))
      : call({ action: "open_public_page_offer", payload: { target, intent_id } }, "projection"),
    async subscribePublicPageOffers(listener) {
      if (!hasNativeBrowserRuntime()) return () => undefined;
      const unlisten = await listen("chat-browser:public-offers-changed", listener);
      listener();
      return unlisten;
    },
    closeTab: (id) => call({ action: "close_tab", payload: { browser_instance_id: id } }, "projection"),
    closePage() {
      ending = true;
      return enqueue(async () => {
        if (pageId === null) return;
        const response = await invokeChat({ action: "page", payload: { page_id: pageId, action: { action: "close_page" } } });
        if (response.kind !== "closed") throw new Error("Invalid chat browser close response");
        pageId = null;
      });
    },
    surface: {
      snapshot: async () => (await projection()).snapshot,
      subscribe: (listener) => subscribe(({ snapshot }) => listener(snapshot)),
      subscribeSurfaceFocus: async (listener) => {
        if (!hasNativeBrowserRuntime()) return () => undefined;
        return listen<string>("chat-browser:surface-focused", ({ payload }) => listener(payload));
      },
      navigate: async (browser_instance_id, url) =>
        (await call({ action: "navigate", payload: { browser_instance_id, url } }, "projection")).snapshot,
      syncSurface: async (browser_instance_id, surface_session_id, bounds, opacity, visible, regions) =>
        (await call({
          action: "sync_surface", payload: {
            browser_instance_id, surface_session_id, bounds, visible,
            opacity_percent: normalizeBrowserSurfaceOpacityPercent(opacity), visible_regions: [...regions],
          },
        }, "surface")).result,
      releaseSurface: async (browser_instance_id, surface_session_id) =>
        (await call({ action: "release_surface", payload: { browser_instance_id, surface_session_id } }, "surface")).result,
    },
  };
}
