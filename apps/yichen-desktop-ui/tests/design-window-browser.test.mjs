import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";
import { designPhoto, designVideo } from "./fixtures/design-window-media.mjs";

const pageOne = "**第一周**，三个小组共报名 50 人。\n\n```yc1\n{\"type\":\"bar\",\"title\":\"分组报名\",\"unit\":\"人\",\"values\":[[\"甲\",13],[\"乙\",21],[\"丙\",16]]}\n```\n\n| 组别 | 甲 | 乙 | 丙 |\n|---|---|---|---|\n| 人数 | 13 | 21 | 16 |";
const mediaSlot = (material, paired = {}) => "```yc1\n" + JSON.stringify({ type: "media", ref: material.metadata.ref, ...paired }) + "\n```";
const pictureProse = "先观察右图的青色区域，再用颜色和方向描述。";
const pictureCaption = "青色竖幅 · 合成观察图";
const pageWithMaterials = [pageOne, mediaSlot(designPhoto, { side: "right", text: pictureProse, caption: pictureCaption }),
  mediaSlot(designVideo), ...Array.from({ length: 10 }, (_, i) => `阶段 ${i + 1}：${"读每段并比较观察记录。".repeat(12)}`)].join("\n\n");
const fixture = `
import { useReducer } from "react";
import { createRoot } from "react-dom/client";
import { useApplicationStyleSheet } from "./apps/yichen-desktop-ui/src/design/application-style.js";
import { useAuthenticatedDesktopStyleSheet } from "./apps/yichen-desktop-ui/src/ui/authenticated-desktop-style.js";
import { WindowLayer } from "./apps/yichen-desktop-ui/src/ui/window-layer.js";
import { designDesktopWindowInput, initialWindowManagerState, windowPresentation, windowReducer } from "./apps/yichen-desktop-ui/src/windows/window-state.js";
import { InteractiveConversationProvider } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-workbench.js";
import { createAuthenticatedServerRuntimeBundle } from "./apps/yichen-desktop-ui/src/platform/authenticated-server-runtime-bundle.js";
import { interactiveAttachmentRuntime } from "./apps/yichen-desktop-ui/src/platform/interactive-attachment-runtime.js";
import { fixtureHistoryPage } from "./apps/yichen-desktop-ui/tests/fixtures/session-history-fixture.js";
const id = n => n.toString(16).padStart(32, "0");
const workspace = "synthetic-design";
const person = "a".repeat(64);
const auth = { phase:"authenticated", person_id:person, personal_workspace_id:workspace };
const workspacePage = { kind:"local_personal", workspace_id:workspace };
const modeStatus = { mode:"personal", capability_policy:{desktop_workspace:true} };
const serverRuntimes = createAuthenticatedServerRuntimeBundle("design-browser-fixture");
const windowInput = designDesktopWindowInput();
const makeSession = (projectId, conversationId, title) => ({ title, logical_project:true, project_id:id(projectId), permission_mode:"user_approval",
  owner_epoch:1, session:{authority:"workbench",source_workspace_id:workspace,conversation_id:id(conversationId)},
  target:{kind:"workbench"},state:"open",revision:1,created_at_unix_ms:1,updated_at_unix_ms:1,
  capabilities:{send:true,rename:true,close:true} });
const files = ["chat","pptx","docx"].map((format,i)=>({
  title:["春日阅读","领读幻灯片","分组记录"][i], format, file_id:id(i+50), revision:1,page_count:2,updated_at_ms:1,
}));
const pages = [
  {title:"读书角的报名情况",body:${JSON.stringify(pageOne)}},
  {title:"小组任务",body:"三组轮流摘录段落，互评提问。"},
];
const anchor = makeSession(1,2,"阅读活动课");
const entries = [{session:anchor,files,active_file_id:files[0].file_id}];
const courses = new Map([[anchor.project_id,[anchor]]]);
const assets = ${JSON.stringify([designPhoto, designVideo])};
const classroom = {id:"classroom-lesson",name:"课堂讲义",prompt:"设计一份课堂讲义。"};
let settings = {revision:1,active_template_id:classroom.id,templates:[classroom],
  view:{right_width_percent:30,default_zoom_percent:100}};
let draftId=60;
const drafts=new Map();
const frames=new Map();
const login="e".repeat(64);
const draftRecord=conversation=>JSON.parse(drafts.get(conversation)?.record ?? "null");
window.anchorConversation=anchor.session.conversation_id;
window.anchorDraft=()=>draftRecord(window.anchorConversation)?.text??null;
window.siblings=[];
window.settingWrites=[];
window.materialReads=[];
window.turns=[];
window.copies=[];
window.storageOffline=false;
window.offlineReads=0;
window.created=[];
window.draftDenied=true;
window.holdFocus=false;
window.waiting={};
window.__TAURI_INTERNALS__ = { invoke:async (name,{request})=>{
  const p=request.payload;
  const entry=entries.find(row=>row.session.session.conversation_id===p?.conversation_id);
  const sessions=courses.get(p?.project_id);
  const session=sessions?.find(row=>row.session.conversation_id===p?.conversation_id);
  let data;
  if (window.holdFocus && ["conversation_framework_session_history_read","llm_interactive_model_options"].includes(name)) {
    await new Promise(done=>{window.waiting[name]=done;});
  }
  switch(name) {
    case "conversation_framework_design_list": data={entries,next_cursor:null}; break;
    case "conversation_framework_design_create": {
      window.created.push(p.mutation_id);
      if (window.created.length===1) {
        const added=makeSession(4,5,p.title);
        courses.set(added.project_id,[added]);
        entries.unshift({session:added,files:[],active_file_id:null});
        throw "fixture.response_lost";
      }
      data={entry:entries[0]};break;
    }
    case "conversation_framework_design_select":
    case "conversation_framework_design_view": {
      if (window.storageOffline && name.endsWith("view")) {
        window.offlineReads+=1;
        throw "conversation.framework.storage_unavailable";
      }
      if (name.endsWith("select")) entry.active_file_id=p.file_id;
      const file=entry.files.find(item=>item.file_id===entry.active_file_id);
      const unchanged=!!file && p.known_file_id===file.file_id && p.known_revision===file.revision;
      const filePages=file?.format==="chat" ? [{...pages[0],body:${JSON.stringify(pageWithMaterials)}},pages[1]] : pages;
      data={entry,unchanged,file:!file||unchanged?null:{...file,pages:filePages}};break;
    }
    case "conversation_framework_design_settings_get": data={settings,default_template:classroom}; break;
    case "conversation_framework_design_settings_save": {
      const {expected_revision,...values}=p;
      if (expected_revision!==settings.revision) throw "conversation.framework.settings_conflict";
      window.settingWrites.push(p);
      settings={...values,revision:expected_revision+1};
      data={settings,default_template:classroom}; break;
    }
    case "conversation_framework_design_sessions_list":
      if (!entry || session?.owner_epoch!==p.owner_epoch) throw "conversation.framework.session_denied";
      data={sessions}; break;
    case "conversation_framework_design_sessions_create": {
      if (!entry || session?.owner_epoch!==p.owner_epoch) throw "conversation.framework.session_denied";
      const child=makeSession(1,7,p.title);
      if (sessions.some(item=>item.session.conversation_id===child.session.conversation_id)) throw "fixture.duplicate_session";
      sessions.push(child);
      window.siblings.push({project:p.project_id,anchor:p.conversation_id,child:child.session.conversation_id,mutation_id:p.mutation_id});
      data={session:child}; break;
    }
    case "conversation_framework_design_session":
      if (!session || session.owner_epoch!==p.owner_epoch) throw "conversation.framework.session_denied";
      data=session; break;
    case "conversation_framework_design_materials_list":
      if (!entry || session?.owner_epoch!==p.owner_epoch) throw "conversation.framework.session_denied";
      data={materials:session===anchor?assets.map(asset=>asset.metadata):[]}; break;
    case "conversation_framework_design_materials_read": {
      const asset=assets.find(item=>item.metadata.ref===p.ref);
      if (session!==anchor || p.owner_epoch!==anchor.owner_epoch || !asset || p.offset!==0) throw "conversation.framework.design_material_unavailable";
      window.materialReads.push({project:p.project_id,conversation:p.conversation_id,ref:p.ref});
      data={...asset.metadata,offset:p.offset,sha256:asset.sha256,bytes_base64:asset.bytes_base64}; break;
    }
    case "conversation_framework_session_history_read":
      data={...fixtureHistoryPage(p,frames.get(p.conversation_id)??[]),...(session===anchor?window.livePage:{})}; break;
    case "conversation_framework_presentation_read": data={projection_id:p.projection_id,intent:null};break;
    case "desktop_private_composer": {
      const owner=courses.get(p.project)?.find(row=>row.session.conversation_id===p.conversation);
      if (p.design!==true || p.person!==person || p.workspace!==workspace || !owner || p.owner_epoch!==owner.owner_epoch || window.draftDenied) {
        throw "desktop.private_composer_denied";
      }
      const prev=drafts.get(p.conversation);
      if(p.action.kind==="read") data={login,...(prev??{record:null,revision:null})};
      else {
        if (p.action.login!==login) throw "desktop.private_composer_denied";
        if (p.action.expected!==(prev?.revision??null)) throw "desktop.private_composer_conflict";
        const next={revision:id(++draftId),record:p.action.record};
        drafts.set(p.conversation,next); data={revision:next.revision};
      }
      break;
    }
    case "llm_interactive_model_options": data={default_model_option_ref:"main",settings_revision:1,catalog_revision:1,
      options:[{model_option_ref:"main",display_name:"测试对话模型",operations:["chat"],capabilities:[],
        enabled:true,selectable:true,health:"healthy"}]};break;
    case "llm_interactive_turn_start": {
      const pending=draftRecord(p.conversation_id)?.pending;
      const stored=pending?.state==="unknown" && pending.command.request.request_id===p.request_id && pending.command.request.text===p.text;
      if (!stored || !session || session===anchor) throw "validation.request_rejected";
      window.turns.push({project:p.project_id,conversation:p.conversation_id,text:p.text,template:settings.active_template_id,stored});
      const turn={turn_id:id(80),turn_epoch:id(81)};
      data={...turn,action:"start",disposition:"accepted",request_id:p.request_id,request_sha256:"c".repeat(64),
        text:p.text,model_option_ref:"main",attachment_ids:[]};
      frames.set(p.conversation_id,[{"version":1,sequence:1,event_id:id(82),kind:"turn.command",payload:data},
        {version:1,sequence:2,event_id:id(83),kind:"turn.state",payload:{...turn,state:"completed"}}]);
      break;
    }
    case "system_file_picker_save_file": {
      window.copies.push(p.file.format);
      data={status:"saved",size_bytes:p.file.bytes.length};break;
    }
    default: throw "fixture.unsupported_command";
  }
  return structuredClone({...request,outcome:{status:"succeeded",data}});
}};
function Shell() {
  useApplicationStyleSheet();
  useAuthenticatedDesktopStyleSheet();
  const [manager,dispatch]=useReducer(windowReducer,initialWindowManagerState,
    state=>windowReducer(state,{type:"window.open",window:windowInput}));
  const projection=manager.windows.find(window=>window.id===windowInput.id);
  const fullscreen=projection?.maximized===true && windowPresentation(projection)==="desktop";
  return <InteractiveConversationProvider active={false} workspaceId={workspace}
    presentationOwnerId={person} attachmentRuntime={interactiveAttachmentRuntime} scheduleRuntime={undefined}>
    <div className="desktop-system" data-design-app-fullscreen={fullscreen}>
      <div className="desktop-underlay" style={{"--next-rail":"72px","--next-sidebar":"0px","--next-top":"48px"}}>
        <main className="desktop-work-area">
          <header className="next-topbar">
            <button type="button" id="restore" onClick={()=>dispatch({type:"window.open",window:windowInput})}>设计窗口</button>
            <button type="button" id="edit-layout" onClick={()=>dispatch({type:"layout.edit_started"})}>编辑桌面</button>
            <button type="button" id="cancel-layout" onClick={()=>dispatch({type:"layout.edit_cancelled"})}>取消编辑</button>
          </header>
          <div className="desktop-stage">
            <WindowLayer manager={manager} dispatch={dispatch} auth={auth} modeStatus={modeStatus}
              workspacePage={workspacePage} serverRuntimes={serverRuntimes} onActivitySelectionChange={()=>{}}
              onOpenFullPage={()=>{throw new Error("design must maximize in place");}}
              onRequestWindowPresentation={(windowId,presentation)=>dispatch({type:"window.presentation_changed",windowId,presentation})} />
          </div>
        </main>
      </div>
    </div>
  </InteractiveConversationProvider>;
}
createRoot(document.querySelector("#root")).render(<Shell/>);
`;

test("the standard design window preserves reading, design drafts, and materials through its local workflows", {timeout: 90_000}, async t => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT;
  const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(scratch && evidence && basename(scratch) === "scratch" && basename(evidence) === "evidence" &&
    dirname(scratch) === dirname(evidence) && dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"));
  const options = await createBuildOptions(scratch, {production:true,splitting:false,entryPointNames:[]});
  const result = await build({...options,
    stdin:{contents:fixture,sourcefile:"design-desk.tsx",loader:"tsx",resolveDir:root},
    outdir:undefined,outfile:resolve(scratch,"desk.js"),sourcemap:false,write:false,logLevel:"warning"});
  const assets = new Map(result.outputFiles.map(file=>["/"+basename(file.path),file.contents]));
  const origin="https://design-window.invalid";
  const browser=await createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE??"playwright").chromium.launch({
    executablePath:process.env.YICHEN_BROWSER_EXECUTABLE_PATH, headless:true,
    args:["--disable-background-networking","--no-proxy-server","--host-resolver-rules=MAP * ~NOTFOUND"]});
  try {
    const page=await browser.newPage({viewport:{width:1440,height:860},serviceWorkers:"block"});
    const errors=[];
    const unexpectedNetwork=[];
    page.on("pageerror",e=>errors.push(e.message));
    page.setDefaultTimeout(5500);
    await page.addInitScript(()=>{
      window.designRevoked=[];
      const revoke=URL.revokeObjectURL.bind(URL);
      URL.revokeObjectURL=url=>{revoke(url);window.designRevoked.push(url);};
    });
    await page.route("**/*",route=>{
      const url=new URL(route.request().url());
      if (url.origin!==origin) {
        if (url.protocol==="http:" || url.protocol==="https:") unexpectedNetwork.push(url.origin);
        return route.abort();
      }
      if(url.pathname==="/")return route.fulfill({contentType:"text/html;charset=utf-8",body:
        '<!doctype html><html lang="zh-CN"><meta charset="utf-8"><link rel="icon" href="data:,"><link rel="stylesheet" href="/desk.css"><div id="root" class="desktop-ui-v2 ui-next" style="width:100vw;height:100vh"></div><script type="module" src="/desk.js"></script></html>'});
      const data=assets.get(url.pathname);
      if(!data)return route.abort();
      return route.fulfill({body:Buffer.from(data),contentType:url.pathname.endsWith(".css")?"text/css":"text/javascript"});
    });
    const click=name=>page.getByRole("button",{name,exact:true}).click();
    const shot=name=>page.screenshot({path:resolve(evidence,name+".png")});
    const saved=page.locator(".design-window__saved"), canvas=saved.locator(".design-canvas"), panel=page.locator(".design-window");
    const frame=page.locator(".desktop-window[data-design-window]");
    const composer=page.locator(".design-chat textarea").first();
    const modelButton=".conversation-model-picker__trigger:not(.design-template-picker__trigger)";
    try {
      await page.goto(origin);
      await page.locator('.design-canvas[data-format="chat"] table').first().waitFor();
      await click("锁定视窗");
      const original=await frame.boundingBox();
      await page.locator("#edit-layout").click();
      assert.ok(await frame.isVisible());
      const shield=await frame.locator(".window-edit-drag-shield").boundingBox();
      await page.mouse.move(shield.x+18,shield.y+18);
      await page.mouse.down();
      await page.mouse.move(shield.x+63,shield.y+18,{steps:3});
      await page.mouse.up();
      assert.notEqual((await frame.boundingBox()).x,original.x);
      await page.locator("#cancel-layout").click();
      assert.deepEqual(await frame.boundingBox(),original);
      await click("解锁视窗");
      // A copy menu can restore window focus. Hold both native replies so even
      // a single layout jump on the already confirmed conversation is visible.
      const denied=page.getByText("本机草稿的身份或会话权限已失效",{exact:false});
      const retryDraft=page.getByRole("button",{name:"重新核对草稿权限"});
      const picker=page.locator(".design-chat "+modelButton);
      await denied.waitFor();
      await picker.filter({hasText:"测试对话模型"}).waitFor();
      const layout=()=>page.locator(".design-chat").evaluate((root,modelButton)=>({
        messages:root.querySelector(".interactive-session__messages").clientHeight,
        editor:root.querySelector("textarea").getBoundingClientRect().top,
        model:root.querySelector(modelButton).textContent,
        retry:!!Array.from(root.querySelectorAll("button")).find(b=>b.textContent==="重新核对草稿权限")
      }),modelButton);
      const before=await layout();
      await denied.evaluate(el=>{
        window.getSelection().selectAllChildren(el);
        el.dispatchEvent(new Event("copy",{bubbles:true,cancelable:true}));
        window.holdFocus=true;
        window.dispatchEvent(new Event("blur"));
        window.dispatchEvent(new Event("focus"));
      });
      await page.waitForFunction(()=>Object.keys(window.waiting).length===2);
      await page.waitForFunction(selector=>document.querySelector(".design-chat "+selector)?.disabled,modelButton);
      assert.deepEqual(await layout(),before);
      assert.ok(await retryDraft.isDisabled());
      assert.ok(await composer.evaluate(el=>el.readOnly));
      await page.evaluate(()=>{
        window.holdFocus=false;
        window.getSelection().removeAllRanges();
        Object.values(window.waiting).forEach(done=>done());
        window.draftDenied=false;
      });
      await retryDraft.click();
      await denied.waitFor({state:"detached"});
      const originalDraft="第二页改成小组任务";
      await composer.fill(originalDraft);
      await page.waitForFunction(text=>window.anchorDraft()===text,originalDraft);

      await click("设计设置");
      const settingsDialog=page.getByRole("dialog",{name:"设计设置"});
      await settingsDialog.getByRole("tab",{name:"提示词"}).click();
      await settingsDialog.getByRole("button",{name:"新增模板"}).click();
      await settingsDialog.getByLabel("名称",{exact:true}).fill("图文观察");
      await settingsDialog.getByRole("textbox",{name:/^提示词/}).fill("写下看图发现和一个课堂问题。");
      await settingsDialog.getByRole("button",{name:"保存",exact:true}).click();
      await settingsDialog.waitFor({state:"detached"});
      await click("使用模板：课堂讲义");
      const templateChoices=page.getByRole("listbox",{name:"使用模板"});
      assert.equal(await templateChoices.getByRole("option",{name:"课堂讲义"}).getAttribute("aria-selected"),"true");
      await templateChoices.getByRole("option",{name:"图文观察"}).click();
      await page.getByRole("button",{name:"使用模板：图文观察",exact:true}).waitFor();
      const writes=await page.evaluate(()=>window.settingWrites);
      assert.deepEqual(writes.map(item=>item.expected_revision),[1,2]);
      const selectedTemplate=writes[0].templates.find(template=>template.name==="图文观察");
      assert.equal(selectedTemplate.prompt,"写下看图发现和一个课堂问题。");
      assert.equal(writes[1].active_template_id,selectedTemplate.id);
      assert.equal(await composer.inputValue(),originalDraft);

      await click("课件素材");
      const library=page.getByRole("region",{name:"课件素材"});
      await library.getByRole("button",{name:"移除 "+designPhoto.metadata.name,exact:true}).waitFor();
      await library.getByRole("button",{name:"移除 "+designVideo.metadata.name,exact:true}).waitFor();
      assert.equal(await library.getByText("来源：design-provenance.invalid").getAttribute("title"),designPhoto.metadata.source_url);
      await shot("materials-library");
      await click("课件素材");
      const pair=canvas.locator('.conversation-media-pair[data-side="right"]');
      const image=pair.locator(".design-image__view img");
      await image.waitFor();
      const picture=await pair.evaluate(async element=>{
        const photo=element.querySelector("img");
        await photo.decode();
        const pixels=document.createElement("canvas");
        pixels.width=photo.naturalWidth;pixels.height=photo.naturalHeight;
        const ink=pixels.getContext("2d");ink.drawImage(photo,0,0);
        const frame=photo.getBoundingClientRect();
        const visual=element.querySelector(".conversation-media-pair__visual").getBoundingClientRect();
        const prose=element.querySelector(":scope > p").getBoundingClientRect();
        return {size:[pixels.width,pixels.height],ratio:frame.width/frame.height,
          pixel:[...ink.getImageData(8,20,1,1).data],right:prose.right<=visual.left+1};
      });
      assert.deepEqual(picture.size,[18,42]);
      assert.ok(Math.abs(picture.ratio-18/42)<.025 && picture.pixel[1]>100 && picture.pixel[1]>picture.pixel[0]+40);
      assert.equal(picture.right,true);
      await pair.getByText(pictureProse,{exact:true}).waitFor();
      await pair.getByText(pictureCaption,{exact:true}).waitFor();
      await pair.locator(".design-image__view").click();
      const fullImage=page.getByRole("dialog",{name:designPhoto.metadata.name});
      await fullImage.locator("img").waitFor();
      await fullImage.getByRole("button",{name:"关闭大图"}).click();
      await fullImage.waitFor({state:"hidden"});

      const player=canvas.locator("video");
      assert.equal(await player.count(),0);
      assert.equal(await page.evaluate(ref=>window.materialReads.filter(read=>read.ref===ref).length,designVideo.metadata.ref),0);
      await click("播放 "+designVideo.metadata.name);
      await player.waitFor();
      await page.waitForFunction(()=>document.querySelector(".design-window__saved video")?.src.startsWith("blob:"));
      const clip=await player.evaluate(node=>{
        window.playingClip=node;
        return {url:node.src,controls:node.controls,autoplay:node.autoplay};
      });
      assert.equal(clip.controls,true);
      assert.equal(clip.autoplay,false);
      if (await player.evaluate(node=>node.paused && node.currentTime===0)) {
        await player.focus();
        await page.keyboard.press("Space");
      }
      await page.waitForFunction(()=>document.querySelector(".design-window__saved video")?.currentTime>.08);
      const videoFrame=await player.evaluate(node=>{
        const pixels=document.createElement("canvas");
        pixels.width=node.videoWidth;pixels.height=node.videoHeight;
        const ink=pixels.getContext("2d");ink.drawImage(node,0,0);
        return {size:[pixels.width,pixels.height],pixel:[...ink.getImageData(10,8,1,1).data]};
      });
      assert.deepEqual(videoFrame.size,[32,16]);
      assert.ok(videoFrame.pixel[2]>160 && videoFrame.pixel[2]>videoFrame.pixel[1]+45);
      await shot("materials-playback");

      await canvas.evaluate(node=>{window.courseCanvas=node;});
      await click("返回对话列表");
      await page.getByRole("list",{name:"当前课件的对话"}).getByText("阅读活动课",{exact:true}).waitFor();
      await click("新建对话");
      const newConversation=page.getByRole("form",{name:"新建课件对话"});
      await newConversation.getByLabel("对话名称").fill("分组观察对话");
      await newConversation.getByRole("button",{name:"创建",exact:true}).click();
      await page.locator(".design-chat h2").getByText("分组观察对话",{exact:true}).waitFor();
      await composer.waitFor();
      assert.equal(await composer.inputValue(),"");
      assert.ok(await canvas.evaluate(node=>node===window.courseCanvas));
      assert.ok(await player.evaluate(node=>node===window.playingClip));
      const siblingDraft="比较图片方向，只出一个课堂提问。";
      await composer.fill(siblingDraft);
      await click("发送消息");
      await page.waitForFunction(()=>window.turns.length===1 && document.querySelector(".design-chat textarea")?.value==="");
      const claims=await page.evaluate(()=>({siblings:window.siblings,turns:window.turns,anchor:window.anchorConversation,draft:window.anchorDraft()}));
      assert.equal(claims.siblings.length,1);
      assert.match(claims.siblings[0].mutation_id,/^[a-f0-9]{32}$/u);
      assert.equal(claims.siblings[0].anchor,claims.anchor);
      assert.deepEqual(claims.turns,[{project:claims.siblings[0].project,conversation:claims.siblings[0].child,text:siblingDraft,
        template:selectedTemplate.id,stored:true}]);
      assert.equal(claims.draft,originalDraft);
      await click("返回对话列表");
      await page.locator(".design-chat__conversation-row").filter({hasText:"阅读活动课"}).click();
      await page.waitForFunction(text=>document.querySelector(".design-chat textarea")?.value===text,originalDraft);
      await composer.evaluate(el=>{window.savedComposer=el;});
      const ratio=(await canvas.boundingBox()).width/(await panel.boundingBox()).width;
      assert.ok(ratio>0.67 && ratio<0.71);
      await shot("document");
      await canvas.locator(".design-canvas__viewport").evaluate(async reader=>{
        window.readingViewport=reader;
        reader.scrollTop=92;
        await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
      });
      const readerState=()=>saved.evaluate(node=>{
        const reading=node.querySelector(".design-canvas");
        const reader=reading.querySelector(".design-canvas__viewport");
        const bounds=reading.getBoundingClientRect();
        const viewport=reader.getBoundingClientRect();
        return {same:reading===window.courseCanvas && reader===window.readingViewport,
          inert:node.inert,visibility:getComputedStyle(node).visibility,
          bounds:[bounds.x,bounds.y,bounds.width,bounds.height],viewport:[viewport.x,viewport.y,viewport.width,viewport.height],
          scroll:reader.scrollTop,height:reader.scrollHeight,text:reading.textContent};
      });
      const originalReading=await readerState();
      assert.ok(originalReading.same && originalReading.scroll>0);
      const checkOriginal=async inert=>assert.deepEqual(await readerState(),{...originalReading,inert});
      const live = async (revision, body) => page.evaluate(({revision,body}) => {
        window.livePage={live_revision:revision,live_items:[],...(body===null?{}:{
          design_preview:{format:"pptx",title:"讨论与分享",page_title:"用图读数",page_number:2,body}
        })};
        window.dispatchEvent(new Event("focus"));
      },{revision,body});
      const preview=page.locator(".design-canvas--writing");
      await live(1,"比较甲、乙的");
      await preview.filter({hasText:"比较甲、乙的"}).waitFor();
      assert.equal(await preview.getAttribute("data-format"),"pptx");
      assert.equal(await preview.getAttribute("data-docked"),"true");
      assert.ok(await saved.isVisible());
      await checkOriginal(true);
      const docked=await preview.boundingBox();
      const [,,savedWidth,savedHeight]=originalReading.bounds;
      assert.ok(docked.height>100 && docked.height<savedHeight*.65 && Math.abs(docked.width-savedWidth)<=1);
      assert.ok(Math.abs(docked.y+docked.height-originalReading.bounds[1]-savedHeight)<=1);
      await preview.evaluate(node=>{window.previewNode=node;window.previewViewport=node.querySelector(".design-canvas__viewport");});
      assert.equal(await page.getByRole("button",{name:"另存为",exact:true}).isDisabled(),true);
      assert.equal(await page.getByLabel("已自动保存").count(),0);
      await live(2,"比较甲、乙的**雨量**，相差多少？");
      await preview.locator("strong").filter({hasText:"雨量"}).waitFor();
      const samePreview=()=>preview.evaluate(node=>node===window.previewNode && node.querySelector(".design-canvas__viewport")===window.previewViewport);
      assert.ok(await samePreview());
      assert.deepEqual(await preview.boundingBox(),docked);
      await checkOriginal(true);
      assert.equal(await page.locator(".design-chat").getByText("用图读数").count(),0);
      await shot("live-page");
      await click("展开预览");
      assert.equal(await preview.getAttribute("data-docked"),"false");
      assert.ok((await preview.boundingBox()).height>docked.height*1.5 && await samePreview());
      await checkOriginal(true);
      await shot("live-expanded");
      await click("还原预览");
      assert.equal(await preview.getAttribute("data-docked"),"true");
      assert.deepEqual(await preview.boundingBox(),docked);
      await live(3,null);
      await preview.waitFor({state:"detached"});
      assert.ok(await canvas.isVisible());
      assert.equal(await canvas.getAttribute("data-format"),"chat");
      await checkOriginal(false);
      assert.equal(await composer.inputValue(),originalDraft);
      assert.deepEqual(await page.evaluate(()=>window.copies),[]);
      await click("另存为");await click("离线网页 (.html)");
      await page.waitForFunction(()=>window.copies.join()==="html");
      await live(4,"待撤回的另一份试写");
      await preview.waitFor();
      await click("文件列表");await page.locator(".design-library__file").filter({hasText:"领读幻灯片"}).click();
      await preview.waitFor({state:"detached"});
      await player.waitFor({state:"detached"});
      await page.waitForFunction(url=>window.designRevoked.includes(url),clip.url);
      assert.deepEqual(await page.evaluate(()=>[window.playingClip.isConnected,window.playingClip.hasAttribute("src"),window.playingClip.paused]),[false,false,true]);
      const wire=await page.evaluate(()=>({reads:window.materialReads,anchor:window.anchorConversation}));
      assert.deepEqual(new Set(wire.reads.map(read=>read.ref)),new Set([designPhoto.metadata.ref,designVideo.metadata.ref]));
      assert.ok(wire.reads.every(read=>read.project===claims.siblings[0].project && read.conversation===wire.anchor));
      await live(5,"同一次试写的后续片段");
      await page.waitForFunction(selector=>!document.querySelector(".design-chat "+selector)?.disabled,modelButton);
      assert.equal(await preview.count(),0);
      await live(6,null);
      await page.locator('.design-canvas[data-format="pptx"]').waitFor();
      await click("下一页");
      await click("软件内全屏");
      await page.waitForFunction(()=>document.querySelector(".desktop-window[data-design-window]")?.getBoundingClientRect().width===innerWidth);
      assert.equal(await page.evaluate(()=>!!document.fullscreenElement),false);
      await click("显示器全屏");
      await page.waitForFunction(()=>document.fullscreenElement?.querySelector(".design-window")?.dataset.mode==="display");
      assert.ok(await composer.isVisible());
      await click("文档全屏");
      await page.waitForFunction(()=>document.fullscreenElement?.querySelector(".design-window")?.dataset.mode==="document");
      assert.ok(!await composer.isVisible());
      await click("打开悬浮对话");
      assert.equal(await composer.inputValue(),originalDraft);
      assert.ok(await composer.evaluate(el=>el===window.savedComposer));
      assert.equal(await page.locator(".design-chat__bar").count(),1);
      assert.ok(await page.getByRole("button",{name:"退出文档全屏"}).evaluate(el=>!!el.closest(".design-canvas__bar")));
      await shot("lesson");
      await click("收起对话");
      await click("退出文档全屏");
      await page.locator('.design-window[data-mode="app"]').waitFor();
      await click("还原窗口");
      await click("文件列表");await page.locator(".design-library__file").filter({hasText:"分组记录"}).click();
      await page.locator('.design-canvas[data-format="docx"]').waitFor();
      await click("最小化窗口");assert.ok(!await panel.isVisible());
      await page.evaluate(()=>{window.storageOffline=true;});
      await page.locator("#restore").click();
      const storageNotice=page.locator(".design-window__notice");
      await storageNotice.filter({hasText:"无法打开本机设计存储"}).waitFor();
      assert.ok(await page.getByRole("button",{name:"另存为",exact:true}).isDisabled());
      await click("刷新文件");
      await storageNotice.filter({hasText:"刷新失败：无法打开本机设计存储"}).waitFor();
      assert.equal(await page.evaluate(()=>window.offlineReads),2);
      await page.evaluate(()=>{window.storageOffline=false;});
      await click("刷新文件");
      await storageNotice.waitFor({state:"detached"});
      assert.ok(await page.locator('.design-canvas[data-format="docx"]').isVisible());
      assert.deepEqual(await page.evaluate(()=>window.created),[]);
      await page.setViewportSize({width:666,height:820});
      await page.waitForFunction(()=>document.querySelector(".design-window__divider")?.getClientRects().length===0);
      await page.locator(".design-window__notice").waitFor({state:"detached"});
      const rect=await panel.boundingBox();
      assert.ok(rect.x>=0 && rect.x+rect.width<=666 && rect.y>=0 && rect.y+rect.height<=820);
      await shot("narrow");
      assert.ok(await composer.isVisible());
      assert.ok(await page.locator(".design-window__bar").evaluate(el=>el.scrollWidth<=el.clientWidth));
      await click("新建设计");
      await page.getByLabel("设计名称").fill("第二份练习");
      await page.locator(".design-create button").click();
      await page.locator(".design-window__notice").filter({hasText:"未确认新建结果"}).waitFor();
      assert.equal(await page.getByLabel("设计名称").inputValue(),"第二份练习");
      await page.locator(".design-create button").click();
      await page.locator(".design-chat h2").filter({hasText:"第二份练习"}).waitFor();
      const keys=await page.evaluate(()=>window.created);
      assert.equal(keys.length,2);
      assert.match(keys[0],/^[a-f0-9]{32}$/u);
      assert.equal(keys[0],keys[1]);
      assert.equal(await canvas.count(),0);
      await click("文件列表");await page.locator(".design-library__title").filter({hasText:"阅读活动课"}).click();
      await page.locator('.design-canvas[data-format="docx"]').waitFor();
      await click("关闭窗口");await panel.waitFor({state:"detached"});
      await page.locator("#restore").click();
      await click("文件列表");await page.locator(".design-library__title").filter({hasText:"阅读活动课"}).click();
      await canvas.locator('[aria-label="读书角的报名情况"]').waitFor();
      await page.waitForFunction(text=>document.querySelector(".design-chat textarea")?.value===text,originalDraft);
      await page.getByRole("button",{name:"使用模板：图文观察",exact:true}).waitFor();
      await click("关闭窗口");await panel.waitFor({state:"detached"});
      assert.deepEqual(errors,[]);
      assert.deepEqual(unexpectedNetwork,[]);
      t.diagnostic("Confirmed two preview updates in the same reader, exact saved scroll/geometry, one sibling send after private persistence, and scoped PNG/MP4 decode with object URL release on file switch.");
    } catch(error) {
      await shot("failure");
      console.error(errors,page.url(),(await page.locator("body").innerText()).slice(0,320));
      throw error;
    }
  } finally {await browser.close();}
});
