import { useState } from "react";
import { createRoot } from "react-dom/client";
import { ConversationMessageContent } from "../../src/modules/conversation/conversation-message-content.js";
import type { ConversationContentV1 } from "../../src/platform/conversation-content.js";
import type { ConversationFileAttachmentV1 } from "../../src/platform/conversation-media-runtime.js";
import "../../src/design/tokens.css";

const host=window as unknown as {__TAURI_INTERNALS__:unknown;attachmentCalls:unknown[]};
host.attachmentCalls=[];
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
  {kind:"text",part_id:"after",text:"正文结束"}]};
const files:ConversationFileAttachmentV1[]=[
  {display_name:"普通记录.txt",file_ref:{version:1,file_id:"c".repeat(32),sha256:"d".repeat(64),byte_length:12,mime_type:"text/plain"}},
  {display_name:"合成音频.wav",file_ref:{version:1,file_id:"e".repeat(32),sha256:"f".repeat(64),byte_length:44,mime_type:"audio/wav"}},
  {display_name:"不执行的附件.html",file_ref:{version:1,file_id:"1".repeat(32),sha256:"2".repeat(64),byte_length:12,mime_type:"text/html"}},
];
function Fixture() {
  const [visible,setVisible]=useState(true);
  return <main style={{maxWidth:720,margin:"20px auto",padding:12,fontFamily:"system-ui",color:"var(--color-text-primary)"}}>
    <button type="button" onClick={() => setVisible(!visible)}>{visible ? "关闭会话" : "打开会话"}</button>
    {visible ? <ConversationMessageContent content={content} legacyText="正文开始[图片：正常图片.png]正文结束"
      files={files} workspaceId={"3".repeat(32)} scope="server" conversationId={"4".repeat(32)} messageId={"5".repeat(32)} remote/> : null}
  </main>;
}
createRoot(document.getElementById("root")!).render(<Fixture/>);
