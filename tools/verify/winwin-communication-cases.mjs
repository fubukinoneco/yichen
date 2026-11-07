import assert from "node:assert/strict";
import { randomBytes, createHash } from "node:crypto";
import { readFile, realpath } from "node:fs/promises";
import { resolve, relative, sep, isAbsolute } from "node:path";
import { invoke as nativeInvoke } from "./native-session.mjs";

// The caller owns the two Apps, normal identities, approvals, isolated roots,
// model fixtures and natural exits. Importing this module launches nothing.
export const WINWIN_CASE_SCOPE="two local Windows clients on distinct loopback addresses; not physical two-PC evidence";
const id=() => randomBytes(16).toString("hex");
const clone=(value) => structuredClone(value);
const hash=(bytes) => createHash("sha256").update(bytes).digest("hex");

export function assertDistinctLoopbackPair(host,guest) {
  const a=new URL(host.endpoint), b=new URL(guest.endpoint);
  for (const endpoint of [a,b]) assert(endpoint.protocol==="https:" && /^127\.0\.0\.[1-9]\d{0,2}$/.test(endpoint.hostname)
    && Number(endpoint.hostname.split(".").at(-1))<=254 && !endpoint.username && !endpoint.password && !endpoint.search && !endpoint.hash);
  assert.notEqual(a.hostname,b.hostname,"The requested fixture needs different local addresses, not only different ports");
  assert.notEqual(host.identity.person_id,guest.identity.person_id,"Human peers require independent normal identities");
  assert.notEqual(host.identity.personal_workspace_id,guest.identity.personal_workspace_id);
}

export async function assertSyntheticCaseRoot(workspace,root) {
  const allowed=await realpath(resolve(workspace,".validation"));
  const actual=await realpath(root), distance=relative(allowed,actual);
  assert(distance && !isAbsolute(distance) && distance!==".." && !distance.startsWith(`..${sep}`),"A dedicated .validation fixture is required");
  assert.equal(resolve(root).toLowerCase(),actual.toLowerCase(),"Do not redirect the fixture through a junction/symlink");
  return actual;
}

function capability(context,endpoint,content,action,arguments_,mutation=false) {
  const key=mutation ? id() : null;
  return (context.invoke ?? nativeInvoke)(endpoint.peer,
    endpoint.localHost ? "server_local_capability_invoke" : "workspace_remote_capability_invoke",
    endpoint.localHost ? "server.local_capability.invoke" : "workspace.remote_capability.invoke",{
      workspace_id:context.workspaceId,content_id:content,action,effect:mutation ? "mutation" : "read_only",
      arguments:key ? {...arguments_,mutation_id:key} : arguments_,...(key ? {idempotency_key:key} : {}),
    }).then((result) => {assert.equal(result.content_id,content);assert.equal(result.action,action);return result.data;});
}
const conversation=(context,endpoint,action,args,mutation=false) => capability(context,endpoint,"server.conversation",action,args,mutation);

export async function readPublishedRoom(context,endpoint) {
  let offset=0, revision=null, sourceRevision=null, source=null, total=null;
  const parts=[];
  for (let count=0;count<128;count++) {
    const result=await capability(context,endpoint,"server.pixel_room","pixel_room.world_read",{channel:"published",byte_offset:offset,
      max_bytes:32768,expected_revision:revision,expected_source_revision:sourceRevision});
    const value=result.range;
    assert.equal(value.source_channel,"published");
    assert(value.total_byte_length>0 && value.total_byte_length<=2*1024*1024);
    if (revision!==null) {assert.equal(value.revision,revision);assert.equal(value.source_revision,sourceRevision);assert.deepEqual(value.published_source,source);assert.equal(value.total_byte_length,total);}
    revision=value.revision;sourceRevision=value.source_revision;source=value.published_source;total=value.total_byte_length;
    parts.push(value.fragment);
    if (value.next_byte_offset===null) {
      const encoded=parts.join("");assert.equal(Buffer.byteLength(encoded),total);
      return {revision,source_revision:sourceRevision,source,world:JSON.parse(encoded),byte_length:total};
    }
    assert(value.next_byte_offset>offset);offset=value.next_byte_offset;
  }
  throw new Error("winwin.pixel_snapshot_too_large");
}

async function messages(context,endpoint,thread) {
  return (await conversation(context,endpoint,"conversation.content_messages_list_v1",{
    thread_id:thread,before_thread_sequence:null,limit:100,
  })).content_message_page.messages;
}

async function readImage(context,endpoint,thread,message,media) {
  const call=context.invoke ?? nativeInvoke;
  const preview=await call(endpoint.peer,"beichen_conversation_media_preview_open","beichen.conversation_media_preview_open",{
    workspace_id:context.workspaceId,scope:"server",conversation_id:thread,message_id:message,media_ref:media,
  });
  try {
    const url=new URL(preview.url);
    assert(["http://yichen-attachment.localhost","yichen-attachment://localhost"].includes(url.origin==="null" ? `${url.protocol}//${url.host}` : url.origin));
    assert.equal(url.pathname,`/${preview.preview_id}`);assert.equal(url.search,"");assert.equal(url.hash,"");
    const bytes=await endpoint.peer.page.evaluate(async (url) => {const response=await fetch(url);if (!response.ok) throw new Error("Native preview failed");return Array.from(new Uint8Array(await response.arrayBuffer()));},preview.url);
    const buffer=Buffer.from(bytes);assert.equal(buffer.length,media.byte_length);assert.equal(hash(buffer),media.sha256);
    return {byte_length:buffer.length,sha256:hash(buffer)};
  } finally {await call(endpoint.peer,"beichen_conversation_attachment_preview_release","beichen.conversation_attachment_preview_release",{preview_id:preview.preview_id});}
}

async function admitFreshCaseContext(context) {
  assertDistinctLoopbackPair(context.host,context.guest);
  const fixtureRoot=await assertSyntheticCaseRoot(context.workspace,context.fixtureRoot);
  for (const endpoint of [context.host,context.guest]) {
    const data=await realpath(endpoint.dataRoot), distance=relative(fixtureRoot,data);
    assert(distance && !isAbsolute(distance) && distance!==".." && !distance.startsWith(`..${sep}`),"Only the lifecycle owner's isolated fixture Data is permitted");
    assert.equal(resolve(endpoint.dataRoot).toLowerCase(),data.toLowerCase());
  }
  assert(context.host.localHost===true && context.guest.localHost===false);
  const call=context.invoke ?? nativeInvoke;
  for (const endpoint of [context.host,context.guest]) {
    const identity=await call(endpoint.peer,"identity_auth_status","identity.auth_status",{});
    assert.equal(identity.phase,"authenticated");assert.equal(identity.person_id,endpoint.identity.person_id);
    assert.equal(identity.personal_workspace_id,endpoint.identity.personal_workspace_id);
  }
  return fixtureRoot;
}

export async function runServerCommunicationCases(context) {
  const fixtureRoot=await admitFreshCaseContext(context);
  return runCommunicationBody(context,fixtureRoot);
}

export async function runExistingHostCommunicationCases(context) {
  // The staged session retains native objects while a caller-only admission is corrected.
  const {assertExistingHostCaseContext}=await import(context.preparation?.host?.current_candidate_cycle?.direct_latest_normal
    ? "./mainline-existing-host-two-client.mjs?staged-media-observation=1" : "./mainline-existing-host-two-client.mjs");
  const {caseContext,...admission}=await assertExistingHostCaseContext(context);
  const result=await runCommunicationBody(caseContext,admission.fixtureRoot);
  return {...result,source_admission:admission};
}

async function runCommunicationBody(context,fixtureRoot) {
  const call=context.invoke ?? nativeInvoke;
  const facts=[];
  for (const [sender,receiver,label] of [[context.host,context.guest,"host-to-guest"],[context.guest,context.host,"guest-to-host"]]) {
    const fixtures=context.fixtures[label];
    assert(fixtures?.content && fixtures?.files?.length>0,"Prepared native media and files are mandatory; do not certify missing lanes");
    const target={kind:"direct_member",member_id:receiver.memberId};
    const sent=await conversation(context,sender,"conversation.message_send",{target,reply_to_message_id:null,body_text:`WINWIN_${label}_${id()}`},true);
    const result=sent.result;
    assert.equal(result.message.author_member_id,sender.memberId);
    assert((await messages(context,receiver,result.thread.thread_id)).some((row) => row.message.message_id===result.message.message_id && row.message.body_text===result.message.body_text));
    const original=clone(fixtures.content);
    const images=original.parts.filter((part) => part.kind==="attachment");
    assert(images.some((part) => part.attachment.media_ref.animated),"Include an actual GIF/animated fixture");
    assert(images.some((part) => part.attachment.metadata.sticker),"Include a native prepared Human sticker fixture");
    assert(images.some((part) => !part.attachment.metadata.sticker && !part.attachment.metadata.meme),"Include an ordinary image fixture");
    const content=await conversation(context,sender,"conversation.content_message_send_v1",{target,reply_to_message_id:null,
      body_text:fixtures.contentLegacyBody,content:original},true);
    assert.deepEqual(content.result.message.content,original);
    const received=(await messages(context,receiver,content.result.thread.thread_id)).find((row) => row.message.message_id===content.result.message.message.message_id);
    assert.deepEqual(received.content,original);
    const transferred=[];
    for (const part of images) transferred.push(await readImage(context,receiver,received.message.thread_id,received.message.message_id,part.attachment.media_ref));
    assert.deepEqual(fixtures.content,original,"Display/transfer must not reorder or replace the caller's original content");
    const fileMessage=await conversation(context,sender,"conversation.file_message_send_v1",{target,reply_to_message_id:null,text:"WINWIN Human files",files:fixtures.files},true);
    const fileResult=fileMessage.result;
    const metadata=await conversation(context,receiver,"conversation.file_metadata_v1",{conversation_id:fileResult.message.thread_id,message_ids:[fileResult.message.message_id]});
    assert.deepEqual(metadata.metadata.messages[0].files,fixtures.files);
    assert.equal(typeof context.saveFile,"function","Explicit details/save verification must be supplied by the native lifecycle owner");
    for (const file of fixtures.files) {
      const saved=await context.saveFile({endpoint:receiver,workspaceId:context.workspaceId,conversationId:fileResult.message.thread_id,
        messageId:fileResult.message.message_id,file});
      const actual=await realpath(saved.path), pathDistance=relative(fixtureRoot,actual);
      assert(pathDistance && !isAbsolute(pathDistance) && !pathDistance.startsWith(`..${sep}`) && pathDistance!=="..");
      const bytes=await readFile(actual);assert.equal(bytes.length,file.file_ref.byte_length);assert.equal(hash(bytes),file.file_ref.sha256);
    }
    facts.push({lane:label,status:"passed",text_message_id:result.message.message_id,content_message_id:received.message.message_id,
      file_message_id:fileResult.message.message_id,media_bytes:transferred,file_count:fixtures.files.length});
  }
  const probe=await conversation(context,context.guest,"conversation.guest_media_capabilities_v1",{});
  assert.deepEqual(probe.capabilities,{version:1,capability:"conversation.guest-media.v1"});
  const local=await readPublishedRoom(context,context.host), remote=await readPublishedRoom(context,context.guest);
  assert.deepEqual(remote,local,"The visitor must read the original Host publication, not its own same-name room");
  assert.equal(remote.source.owner_person_id,context.host.identity.person_id);
  assert.notEqual(remote.source.personal_workspace_id,context.guest.identity.personal_workspace_id);
  return {kind:"winwin_communication_cases",version:1,status:"passed",scope:WINWIN_CASE_SCOPE,lanes:facts,
    guest_media_probe:probe.capabilities,pixel_source:remote.source,
    limitations:["Lifecycle/natural exit, AI execution, revoke/disconnect recovery and UI screenshots require their independent original-owner cases; this result does not certify them."]};
}
