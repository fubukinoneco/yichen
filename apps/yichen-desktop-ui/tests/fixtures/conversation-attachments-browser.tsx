import { useState } from "react";
import { createRoot } from "react-dom/client";
import { ChatLocalDocument, type ChatDocumentBinding, type ChatDocumentController } from "../../src/components/browser/chat-local-document.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { ConversationMessageContent } from "../../src/modules/conversation/conversation-message-content.js";
import type { ChatDocumentOffer } from "../../src/platform/chat-browser-runtime.js";
import type { ConversationContentV1 } from "../../src/platform/conversation-content.js";
import type { ConversationFileAttachmentV1 } from "../../src/platform/conversation-media-runtime.js";

const host=window as unknown as {__TAURI_INTERNALS__:unknown;attachmentCalls:unknown[];documentCalls:unknown[]};
host.attachmentCalls=[];
host.documentCalls=[];
let sequence=0;
host.__TAURI_INTERNALS__={invoke:async (name:string,{request}:{request:{protocol_version:unknown;command_id:string;trace:unknown;payload:Record<string,unknown>}}) => {
  host.attachmentCalls.push({name,payload:request.payload});
  let data:unknown={};
  if (name.endsWith("preview_open")) {
    const reference=request.payload.reference as {file_ref:{mime_type:string;byte_length:number}}|undefined;
    const media=(request.payload.media_ref ?? reference?.file_ref) as {mime_type:string;byte_length:number};
    data={preview_id:`preview-fixture${++sequence}`,url:`http://yichen-attachment.localhost/preview-fixture${sequence}`,
      mime_type:media.mime_type,size_bytes:media.byte_length};
  } else if (name === "beichen_conversation_file_download") data={version:1,status:"cancelled",file_name:null,byte_length:null};
  return {protocol_version:request.protocol_version,command_id:request.command_id,trace:request.trace,outcome:{status:"succeeded",data}};
}};

const media={version:1 as const,media_id:"a".repeat(32),sha256:"b".repeat(64),byte_length:2048,mime_type:"image/png",width:240,height:160,animated:false};
const content:ConversationContentV1={version:1,parts:[{kind:"text",part_id:"before",text:"正文开始"},
  {kind:"attachment",part_id:"image",attachment:{media_ref:media,display_name:"正常图片.png",metadata:{}}},
  {kind:"text",part_id:"after",text:"正文结束；项目草稿 I:\\private\\draft.pdf 不是附件。"}]};
const files:ConversationFileAttachmentV1[]=[
  {display_name:"普通记录.txt",file_ref:{version:1,file_id:"c".repeat(32),sha256:"d".repeat(64),byte_length:12,mime_type:"text/plain"}},
  {display_name:"合成音频.wav",file_ref:{version:1,file_id:"e".repeat(32),sha256:"f".repeat(64),byte_length:44,mime_type:"audio/wav"}},
  {display_name:"不执行的附件.html",file_ref:{version:1,file_id:"1".repeat(32),sha256:"2".repeat(64),byte_length:12,mime_type:"text/html"}},
  {display_name:"第二张图片.png",file_ref:{version:1,file_id:"9".repeat(32),sha256:"a".repeat(64),byte_length:2048,mime_type:"image/png"}},
];

const target: ChatDocumentBinding["target"] = {
  authority: "workbench", project_id: "c".repeat(32), conversation_id: "b".repeat(32), owner_epoch: 1,
};
const documentBinding: ChatDocumentBinding = {
  key: "fixture-conversation", target, active: true,
  canReveal: () => true, reveal: () => { host.documentCalls.push({ action: "reveal" }); },
};
let offers: ChatDocumentOffer[] = [];
let invalidateOffers: (() => void) | undefined;
const documentController: ChatDocumentController = {
  read: async (scope) => {
    host.documentCalls.push({ action: "read", scope });
    return offers;
  },
  open: async (key, scope, id) => {
    host.documentCalls.push({ action: "open", key, scope, id });
    if (key !== documentBinding.key || scope !== target || !offers.some((offer) => offer.intent_id === id)) throw Error("wrong scope");
    offers = offers.map((offer) => offer.intent_id === id
      ? { ...offer, status: "opened", browser_instance_id: `chat-browser-document-${id}` } : offer);
  },
  subscribe: async (callback) => {
    invalidateOffers = callback;
    callback();
    return () => { invalidateOffers = undefined; };
  },
};

function Fixture() {
  useApplicationStyleSheet();
  const [visible,setVisible]=useState(true);
  return <main style={{maxWidth:720,margin:"20px auto",padding:12,fontFamily:"system-ui",color:"var(--color-text-primary)"}}>
    <button type="button" onClick={() => setVisible(!visible)}>{visible ? "关闭会话" : "打开会话"}</button>
    {visible ? <>
      <header className="unified-conversation__bar">
        <button type="button" onClick={() => {
          offers = [
            { intent_id: "6".repeat(32), status: "pending", display_name: "manually-selected-explicitly-delivered-very-long-report-file-name-with-revisions.html", browser_instance_id: null },
            { intent_id: "7".repeat(32), status: "pending", display_name: "chosen.html", browser_instance_id: null },
          ];
          invalidateOffers?.();
        }}>模拟显式交付 HTML</button>
        <ChatLocalDocument controller={documentController} binding={documentBinding} />
      </header>
      {/* This fixture covers local previews; remote downloads are covered by the media unit suite. */}
      <ConversationMessageContent content={content} legacyText="正文开始[图片：正常图片.png]正文结束"
        files={files} workspaceId={"3".repeat(32)} scope="server" conversationId={"4".repeat(32)} messageId={"5".repeat(32)} />
    </> : null}
  </main>;
}
createRoot(document.getElementById("root")!).render(<Fixture/>);
