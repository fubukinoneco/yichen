import { Download, PanelRight } from "lucide-react";
import { useCallback, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { ConversationTargets } from "../../ai/conversation-targets.js";
import { ChatBrowserWorkspace } from "../../components/browser/chat-browser-workspace.js";
import { canAutoRevealChatDocument, ChatLocalDocument } from "../../components/browser/chat-local-document.js";
import type { ChatDocumentTarget, NativeChatBrowserSession } from "../../platform/chat-browser-runtime.js";
import { actOnNativeAttachment, readNativeAttachment, type NativeAttachmentTarget } from "../../platform/conversation-desktop-targets.js";
import { conversationSessionKey } from "../../platform/conversation-session-runtime.js";
import { ConversationBoundedPreview } from "./conversation-bounded-preview.js";
import { ConversationInspector, useConversationInspector, type ConversationInspectorRequest } from "./conversation-inspector.js";

const nativeDocumentTarget: ChatDocumentTarget = { authority: "native" };
const nativeViews = ["files", "browser"] as const;

export function NativeConversationBrowser({ session, children }: Readonly<{
  session: NativeChatBrowserSession;
  children: ReactNode;
}>) {
  const root = useRef<HTMLDivElement>(null);
  const previewSuppressed = useRef(false);
  const layout = useConversationInspector(root, true, 380, 680, 0, false);
  const nativeSession = useMemo<NativeChatBrowserSession>(() => ({
    authority: "native", source_workspace_id: session.source_workspace_id, conversation_id: session.conversation_id,
  }), [session.source_workspace_id, session.conversation_id]);
  const key = conversationSessionKey(nativeSession);
  const [preview, setPreview] = useState<Readonly<{ target: NativeAttachmentTarget; save: (() => Promise<unknown>) | undefined; stamp: number }> | null>(null);
  const [requestedView, setRequestedView] = useState<ConversationInspectorRequest>();
  const requestStamp = useRef(0);
  const reveal = layout.reveal;
  const show = (id: "files" | "browser") => {
    const stamp = ++requestStamp.current;
    setRequestedView({ id, stamp });
    reveal();
    return stamp;
  };
  const read = useCallback(() => preview === null
    ? Promise.reject(new Error("No attachment selected")) : readNativeAttachment(nativeSession, preview.target), [nativeSession, preview]);
  return <ChatBrowserWorkspace enabled nativeSession={nativeSession}>{({ renderBrowser, documents, openLink }) =>
    <ConversationTargets.Provider value={{
      ...(openLink === null ? {} : { openLink: (url) => { show("browser"); return openLink(nativeSession, url); } }),
      openAttachment: (target, save) => setPreview({ target, save, stamp: show("files") }),
      fileAction: (target, action) => target.kind === "native"
        ? actOnNativeAttachment(nativeSession, target, action) : Promise.reject(new Error("Conversation attachment scope mismatch")),
    }}>
    <div className="native-conversation-browser" ref={root} data-inspector={layout.open} data-compact={layout.compact}
    style={{ "--unified-right-width": layout.width + "px" } as CSSProperties}>
    <div className="native-conversation-browser__main">
      <header className="unified-conversation__bar">
        <button type="button" aria-label="会话浏览器侧栏" title="会话浏览器侧栏" aria-pressed={layout.open} onClick={() => {
          previewSuppressed.current = layout.open;
          layout.toggle();
        }}>
          <PanelRight size={16} aria-hidden="true" />浏览器
        </button>
        <ChatLocalDocument key={key} controller={documents} binding={{ key, target: nativeDocumentTarget, active: true,
          canReveal: () => canAutoRevealChatDocument(layout.compact, previewSuppressed.current,
            root.current?.querySelector('[data-view="files"]') != null),
          reveal: () => { show("browser"); },
        }} />
      </header>
      <div className="native-conversation-browser__conversation">{children}</div>
    </div>
    <ConversationInspector root={root} layout={{ ...layout, close: () => {
      previewSuppressed.current = true;
      layout.close();
    } }} visible={layout.open} allowedViews={nativeViews} initialView="browser"
      {...(requestedView === undefined ? {} : { requestedView })} render={(view) =>
        view === "browser" ? renderBrowser(nativeSession, true) : preview === null ? <p>未选择附件</p> : <>
          <ConversationBoundedPreview key={preview.stamp} title={preview.target.name} read={read} />
          {preview.save === undefined ? null : <button type="button" className="interactive-session__control"
            aria-label={`另存为${preview.target.name}`} onClick={() => void preview.save?.()}><Download size={15} aria-hidden="true" />另存为</button>}
        </>} />
  </div></ConversationTargets.Provider>}</ChatBrowserWorkspace>;
}
