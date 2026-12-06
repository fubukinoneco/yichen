import { useState, useSyncExternalStore } from "react";
import { Download, Send, Trash2, MessageCircle } from "lucide-react";
import type { ReadingChat } from "../reading-chat.js";
import type { DeliveredReadingImage } from "../delivered-images.js";
import { ReadingImage } from "./formula.js";

function ChatImage({ image, chat }: { image: DeliveredReadingImage; chat: ReadingChat }) {
  const [failed, setFailed] = useState(false);
  return <figure className="rr-figure" onErrorCapture={() => setFailed(true)}>{failed ? <p>图片无法显示，可重新生成。</p>
    : <ReadingImage source={`data:image/png;base64,${image.dataBase64}`} alt="本轮工作台交付图像" className="rr-chat-image" />}
    <button type="button" className="rr-icon-button" title="保存图片" aria-label="保存图片" onClick={() => void chat.saveImage(image)}><Download size={16} /></button></figure>;
}

export function ChatSidebar({ chat, onAsk }: { chat: ReadingChat; onAsk(text: string): Promise<void> }) {
  const state = useSyncExternalStore(chat.subscribe, chat.getSnapshot);
  const [draft, setDraft] = useState("");
  return <aside className="rr-chat-sidebar" aria-label="随读问答">
    <header><h2><MessageCircle size={17} aria-hidden="true" />随读问答</h2><button type="button" className="rr-icon-button" title="丢弃本轮问答" aria-label="丢弃本轮问答" onClick={chat.discard}><Trash2 size={17} /></button></header>
    <div className="rr-chat-messages" role="log" aria-live="polite">{state.messages.map((message, index) => <section key={index} className={`rr-chat-message rr-chat-${message.role}`}><strong>{message.role === "user" ? "我" : "研读助手"}</strong><p>{message.text}</p>
      {message.images?.map(image => <ChatImage key={image.artifactRef} image={image} chat={chat} />)}{message.imageErrors?.map((error, index) => <p key={index} className="rr-caption">{error}</p>)}
    </section>)}{state.busy ? <p role="status">正在研读当前页面…</p> : null}</div>
    {state.error ? <p className="rr-alert rr-error" role="alert">{state.error}</p> : null}
    <form onSubmit={event => { event.preventDefault(); if (draft.trim() && !state.busy) { void onAsk(draft); setDraft(""); } }}><textarea aria-label="随读问题" placeholder="关于当前内容的问题" maxLength={4000} value={draft} onChange={event => setDraft(event.target.value)} /><button type="submit" className="rr-button rr-primary" disabled={state.busy || !draft.trim()}><Send size={16} aria-hidden="true" />发送</button></form>
  </aside>;
}
