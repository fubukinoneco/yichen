use serde::Deserialize;
use serde_json::json;

use super::backend::BackendVisualPoint;

const MAX_SCANNED_ELEMENTS: u16 = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendPageMeta {
    pub document_token: String,
    pub url: String,
    pub title: String,
    pub ready_state: String,
    pub ready: bool,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub device_scale_milli: u32,
    pub scroll_x_px: i32,
    pub scroll_y_px: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendSemanticNode {
    pub element_id: Option<String>,
    pub role: String,
    pub label: String,
    pub value: Option<String>,
    pub states: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendObservation {
    pub page: BackendPageMeta,
    pub visible_text: String,
    pub nodes: Vec<BackendSemanticNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendFindResult {
    pub page: BackendPageMeta,
    pub element_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendActionResult {
    pub page: BackendPageMeta,
    pub acted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendChallengeSignal {
    pub page: BackendPageMeta,
    pub detected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackendDomSource {
    pub page: BackendPageMeta,
    pub html: String,
}

const COMMON: &str = r#"
const stateKey="__yichen_browser_service_state_v2_4d38b8a1";
const existing=globalThis[stateKey];
const makeToken=()=>{
  const bytes=new Uint8Array(12);
  if(globalThis.crypto&&typeof globalThis.crypto.getRandomValues==="function"){
    globalThis.crypto.getRandomValues(bytes);
    return "doc-"+Array.from(bytes,(value)=>value.toString(16).padStart(2,"0")).join("");
  }
  return "doc-"+Date.now().toString(36)+Math.random().toString(36).slice(2,14);
};
const state=existing&&existing.document===document?existing:{
  document,
  token:makeToken(),
  nextElement:1,
  elements:new Map(),
  mutationRevision:1,
  mutationObserver:null,
  lastActionTarget:null
};
if(state!==existing){
  Object.defineProperty(globalThis,stateKey,{value:state,configurable:true});
}
if(!(state.mutationObserver instanceof MutationObserver)){
  state.mutationObserver=new MutationObserver(()=>{
    state.mutationRevision=Math.min(Number.MAX_SAFE_INTEGER,state.mutationRevision+1);
  });
  state.mutationObserver.observe(document,{subtree:true,childList:true,attributes:true,characterData:true});
}
const clean=(value,maximum)=>String(value??"").replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g,"").replace(/\s+/g," ").trim().slice(0,maximum);
const visible=(element)=>{
  if(!(element instanceof Element)||!element.isConnected){return false;}
  const style=getComputedStyle(element);
  if(style.display==="none"||style.visibility==="hidden"||style.visibility==="collapse"||Number(style.opacity)===0){return false;}
  return element.getClientRects().length>0;
};
const roleOf=(element)=>{
  const explicitValue=clean(element.getAttribute("role"),64).toLowerCase().split(" ")[0];
  const explicit=/^[a-z0-9_-]{1,64}$/.test(explicitValue)?explicitValue:"";
  if(explicit){return explicit;}
  const tag=element.tagName.toLowerCase();
  if(tag==="a"&&element.hasAttribute("href")){return "link";}
  if(tag==="button"){return "button";}
  if(/^h[1-6]$/.test(tag)){return "heading";}
  if(tag==="textarea"){return "textbox";}
  if(tag==="select"){return "combobox";}
  if(tag==="option"){return "option";}
  if(tag==="img"){return "img";}
  if(tag==="li"){return "listitem";}
  if(tag==="input"){
    const type=String(element.type||"text").toLowerCase();
    if(type==="checkbox"){return "checkbox";}
    if(type==="radio"){return "radio";}
    if(type==="button"||type==="submit"||type==="reset"){return "button";}
    if(type==="range"){return "slider";}
    return "textbox";
  }
  if(element.isContentEditable){return "textbox";}
  return "generic";
};
const labelledBy=(element)=>{
  const ids=clean(element.getAttribute("aria-labelledby"),512).split(" ").filter(Boolean).slice(0,8);
  return clean(ids.map((id)=>document.getElementById(id)?.textContent??"").join(" "),256);
};
const labelOf=(element)=>clean(
  element.getAttribute("aria-label")||labelledBy(element)||element.getAttribute("alt")||
  element.getAttribute("title")||(element.labels?Array.from(element.labels).map((label)=>label.innerText).join(" "):"")||
  ("value" in element&&["button","submit","reset"].includes(String(element.type||"").toLowerCase())?element.value:"")||
  element.innerText||element.textContent,
  256
);
const valueOf=(element)=>{
  if(element instanceof HTMLSelectElement){return clean(element.selectedOptions[0]?.textContent||element.value,256);}
  if(element instanceof HTMLInputElement||element instanceof HTMLTextAreaElement){
    return element.type==="password"?null:clean(element.value,256);
  }
  if(element.isContentEditable){return clean(element.innerText,256);}
  return null;
};
const statesOf=(element)=>{
  const states=[];
  if(element.matches(":disabled")||element.getAttribute("aria-disabled")==="true"){states.push("disabled");}
  if(element.getAttribute("aria-expanded")==="true"){states.push("expanded");}
  if(element.getAttribute("aria-expanded")==="false"){states.push("collapsed");}
  if(element.getAttribute("aria-selected")==="true"){states.push("selected");}
  if(element.getAttribute("aria-checked")==="true"||element.checked===true){states.push("checked");}
  if(element.getAttribute("aria-checked")==="mixed"){states.push("mixed");}
  if(document.activeElement===element){states.push("focused");}
  if(element.required===true||element.getAttribute("aria-required")==="true"){states.push("required");}
  if(element.getAttribute("aria-invalid")==="true"){states.push("invalid");}
  return states;
};
const interactive=(element,role)=>["button","link","textbox","checkbox","radio","combobox","option","slider"].includes(role)||element.tabIndex>=0;
const targetFingerprint=(element)=>{
  const rect=element.getBoundingClientRect();
  const form=element instanceof HTMLElement?element.closest("form"):null;
  return JSON.stringify({
    tag:element.tagName.toLowerCase(),
    type:clean(element.getAttribute("type"),64).toLowerCase(),
    name:clean(element.getAttribute("name"),128),
    role:roleOf(element),
    label:labelOf(element),
    disabled:element.matches(":disabled")||element.getAttribute("aria-disabled")==="true",
    readOnly:Boolean(element.readOnly),
    contentEditable:Boolean(element.isContentEditable),
    formMethod:clean(form?.getAttribute("method"),16).toLowerCase(),
    x:Math.round(rect.x*1000),
    y:Math.round(rect.y*1000),
    width:Math.round(rect.width*1000),
    height:Math.round(rect.height*1000),
    visible:visible(element)
  });
};
const targetHandlers=(element)=>({
  click:element.onclick??null,
  input:element.oninput??null,
  change:element.onchange??null,
  keydown:element.onkeydown??null,
  submit:element instanceof HTMLElement?element.closest("form")?.onsubmit??null:null
});
const handlersMatch=(left,right)=>Boolean(left&&right)&&left.click===right.click&&left.input===right.input&&left.change===right.change&&left.keydown===right.keydown&&left.submit===right.submit;
const targetRecord=(element)=>({
  element,
  mutationRevision:state.mutationRevision,
  fingerprint:targetFingerprint(element),
  handlers:targetHandlers(element)
});
const recordIsCurrent=(record)=>Boolean(
  record&&record.element instanceof Element&&record.element.isConnected&&
  record.mutationRevision===state.mutationRevision&&
  record.fingerprint===targetFingerprint(record.element)&&
  handlersMatch(record.handlers,targetHandlers(record.element))
);
const elementId=(element)=>{
  const id="el-"+(state.nextElement++).toString(36)+"-"+state.token.slice(-8);
  state.elements.set(id,targetRecord(element));
  while(state.elements.size>8192){state.elements.delete(state.elements.keys().next().value);}
  return id;
};
const resolveElement=(documentToken,id)=>{
  if(documentToken!==state.token){throw new Error("stale_document");}
  const record=state.elements.get(id);
  if(!recordIsCurrent(record)){state.elements.delete(id);throw new Error("stale_element");}
  return record.element;
};
const rememberActionTarget=(element)=>{state.lastActionTarget=targetRecord(element);};
const resolveLastActionTarget=()=>{
  const record=state.lastActionTarget;
  if(!recordIsCurrent(record)||document.activeElement!==record.element){state.lastActionTarget=null;throw new Error("stale_element");}
  return record.element;
};
const pageMeta=()=>({
  document_token:state.token,
  url:String(location.href),
  title:clean(document.title,256),
  ready_state:String(document.readyState),
  ready:document.readyState==="interactive"||document.readyState==="complete",
  viewport_width_px:Math.max(1,Math.round(innerWidth||document.documentElement?.clientWidth||1)),
  viewport_height_px:Math.max(1,Math.round(innerHeight||document.documentElement?.clientHeight||1)),
  device_scale_milli:Math.max(1,Math.round((devicePixelRatio||1)*1000)),
  scroll_x_px:Math.round(scrollX||0),
  scroll_y_px:Math.round(scrollY||0)
});
"#;

fn wrap(body: &str) -> String {
    let mut script = String::with_capacity(COMMON.len() + body.len() + 512);
    script.push_str("(()=>{try{");
    script.push_str(crate::browser_financial_policy::DOCUMENT_READ_GUARD);
    script.push_str(COMMON);
    script.push_str("const data=(()=>{");
    script.push_str(body);
    script.push_str("})();return JSON.stringify({ok:true,data});}catch(error){const message=error instanceof Error?error.message:\"\";const known=[\"financial_destination_denied\",\"stale_document\",\"stale_element\",\"element_not_visible\",\"element_not_clickable\",\"element_not_editable\",\"select_value_missing\",\"source_unavailable\",\"source_too_large\",\"point_outside_viewport\",\"point_target_missing\",\"visual_state_changed\"];const code=known.includes(message)?message:\"script_failed\";return JSON.stringify({ok:false,error:code});}})()");
    script
}

pub(crate) fn meta_script() -> String {
    wrap("return pageMeta();")
}

/// Detects only fixed, conservative access-challenge signals. It does not
/// attempt to solve, click, disguise, or otherwise interact with a challenge.
pub(crate) fn challenge_signal_script(document_token: &str) -> String {
    let arguments = json!({"documentToken": document_token});
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
const providerFrame=Array.from(document.getElementsByTagName("iframe")).slice(0,256).some((frame)=>{{
  if(!visible(frame)){{return false;}}
  const src=String(frame.getAttribute("src")||"").toLowerCase();
  const title=clean(frame.getAttribute("title"),256).toLowerCase();
  return src.includes("google.com/recaptcha")||src.includes("gstatic.com/recaptcha")||
    src.includes("hcaptcha.com")||
    (src.includes("challenges.cloudflare.com")&&src.includes("turnstile"))||
    src.includes("arkoselabs.com")||title.includes("recaptcha")||title.includes("hcaptcha");
}});
const providerWidget=Array.from(document.querySelectorAll(".g-recaptcha,.h-captcha,.cf-turnstile")).slice(0,256).some((element)=>visible(element));
const providerResponse=Boolean(document.querySelector("textarea[name='g-recaptcha-response'],textarea[name='h-captcha-response'],input[name^='cf_chl_']"));
const cloudflareMarker=Boolean(document.getElementById("challenge-form")||document.querySelector("[id^='cf-chl-'],[class*='cf-chl-']"));
const title=clean(document.title,256).toLowerCase();
const text=clean(document.body?.innerText||"",4096).toLowerCase();
const humanPrompt=/\b(?:verify (?:that )?you are human|checking (?:if |that )?you are human|complete the security check|security verification|captcha)\b/.test(text);
const detected=providerFrame||providerWidget||providerResponse||(cloudflareMarker&&(title==="just a moment..."||humanPrompt));
return {{page:pageMeta(),detected}};
"#
    ))
}

pub(crate) fn observe_script(maximum_nodes: u16, maximum_text_chars: u32) -> String {
    let arguments = json!({
        "maximumNodes": maximum_nodes,
        "maximumTextChars": maximum_text_chars,
        "maximumScannedElements": MAX_SCANNED_ELEMENTS,
    });
    wrap(&format!(
        r#"
const args={arguments};
const nodes=[];
let scanned=0;
for(const element of document.getElementsByTagName("*")){{
  if(scanned++>=args.maximumScannedElements||nodes.length>=args.maximumNodes){{break;}}
  if(!visible(element)){{continue;}}
  const role=roleOf(element);
  const label=labelOf(element);
  const value=valueOf(element);
  if(role==="generic"){{continue;}}
  nodes.push({{
    element_id:interactive(element,role)?elementId(element):null,
    role,
    label,
    value,
    states:statesOf(element)
  }});
}}
const visibleText=clean(document.body?.innerText||"",args.maximumTextChars);
return {{page:pageMeta(),visible_text:visibleText,nodes}};
"#
    ))
}

pub(crate) fn find_script(
    document_token: &str,
    text: &str,
    semantic_role: Option<&str>,
    exact: bool,
    maximum_matches: u16,
) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "text": text,
        "semanticRole": semantic_role,
        "exact": exact,
        "maximumMatches": maximum_matches,
        "maximumScannedElements": MAX_SCANNED_ELEMENTS,
    });
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
const expected=clean(args.text,4096).toLowerCase();
const expectedRole=args.semanticRole?clean(args.semanticRole,64).toLowerCase():null;
const elementIds=[];
let scanned=0;
for(const element of document.getElementsByTagName("*")){{
  if(scanned++>=args.maximumScannedElements||elementIds.length>=args.maximumMatches){{break;}}
  if(!visible(element)){{continue;}}
  const role=roleOf(element);
  if(expectedRole&&role!==expectedRole){{continue;}}
  const candidates=[labelOf(element),valueOf(element),element.innerText].filter(Boolean);
  const matches=args.exact
    ? candidates.some((candidate)=>clean(candidate,4096).toLowerCase()===expected)
    : clean(candidates.join(" "),4096).toLowerCase().includes(expected);
  if(matches){{elementIds.push(elementId(element));}}
}}
return {{page:pageMeta(),element_ids:elementIds}};
"#
    ))
}

/// Returns a bounded, sanitized serialization of the current document. The
/// script is fixed: callers cannot supply selectors or executable source.
pub(crate) fn dom_source_script(document_token: &str, maximum_bytes: u32) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "maximumBytes": maximum_bytes,
    });
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
const root=document.documentElement?.cloneNode(true);
if(!(root instanceof Element)){{throw new Error("source_unavailable");}}
for(const element of Array.from(root.querySelectorAll("script,style,noscript,template,meta"))){{element.remove();}}
const safeAttributeNames=new Set(["id","class","role","title","alt","aria-label","aria-labelledby","aria-describedby","name","type"]);
const sensitiveAssignment=/\b(?:authorization|cookie|set-cookie|api[-_ ]?key|csrf(?:[-_ ]?token)?|xsrf(?:[-_ ]?token)?|password|passwd|secret|token|session(?:[-_ ]?(?:token|id))?|access[-_ ]?token|refresh[-_ ]?token|client[-_ ]?secret|private[-_ ]?key|key)\b\s*(?:(?::|=)\s*(?:(?:bearer|basic)\s+)?|(?:bearer|basic)\s+)[^\s<>"'`;]{{1,512}}/gi;
const sensitiveScheme=/\b(?:bearer|basic)\s+[^\s<>"'`;]{{1,512}}/gi;
const compactToken=/\b(?:eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}|(?:sk|pk|ghp|xox[baprs])-[A-Za-z0-9_-]{{8,}})\b/g;
const urlValue=/\b(?:(?:https?|javascript|data|blob|file):\/\/|(?:javascript|data|blob|file):)[^\s<>"'`;]{{1,1024}}/gi;
const sensitiveName=/^(?:password|passwd|secret|token|cookie|authorization|session|csrf|xsrf|api[-_ ]?key|client[-_ ]?secret|private[-_ ]?key)(?:[-_ ]?(?:token|id|key))?$/i;
const redactSensitive=(value,maximum)=>String(value??"")
  .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g,"")
  .replace(/\s+/g," ").trim().slice(0,maximum)
  .replace(urlValue,"[redacted]")
  .replace(sensitiveAssignment,"[redacted]")
  .replace(sensitiveScheme,"[redacted]")
  .replace(compactToken,"[redacted]");
const textWalker=document.createTreeWalker(root,NodeFilter.SHOW_TEXT);
const textNodes=[];
for(let node=textWalker.nextNode();node;node=textWalker.nextNode()){{textNodes.push(node);}}
for(const node of textNodes){{node.nodeValue=redactSensitive(node.nodeValue,8_192);}}
const commentWalker=document.createTreeWalker(root,NodeFilter.SHOW_COMMENT);
const comments=[];
for(let node=commentWalker.nextNode();node;node=commentWalker.nextNode()){{comments.push(node);}}
for(const comment of comments){{comment.parentNode?.removeChild(comment);}}
for(const element of [root,...Array.from(root.querySelectorAll("*"))]){{
  const tag=element.tagName.toLowerCase();
  const hadContentEditable=element.hasAttribute("contenteditable");
  const originalAttributes=Array.from(element.attributes);
  for(const attribute of originalAttributes){{element.removeAttribute(attribute.name);}}
  for(const attribute of originalAttributes){{
    const name=attribute.name.toLowerCase();
    if(!safeAttributeNames.has(name)){{continue;}}
    const value=redactSensitive(attribute.value,256);
    if(name==="name"&&sensitiveName.test(value)){{continue;}}
    if(value){{element.setAttribute(name,value);}}
  }}
  if(tag==="input"||tag==="textarea"||tag==="output"||hadContentEditable){{element.textContent="";}}
}}
const encoded=new TextEncoder().encode(root.outerHTML);
const limit=Math.min(65_536,Math.max(0,Number(args.maximumBytes)||0));
if(encoded.byteLength>limit){{throw new Error("source_too_large");}}
return {{page:pageMeta(),html:root.outerHTML}};
"#
    ))
}

pub(crate) fn click_script(document_token: &str, element_id: &str) -> String {
    action_script(
        document_token,
        element_id,
        r#"
if(!visible(element)){throw new Error("element_not_visible");}
const clickLabel=element.closest("label");
const clickControl=clickLabel instanceof HTMLLabelElement?clickLabel.control:element;
if(element.matches(":disabled")||element.getAttribute("aria-disabled")==="true"||(clickControl instanceof HTMLInputElement&&String(clickControl.type||"").toLowerCase()==="file")||typeof element.click!=="function"){throw new Error("element_not_clickable");}
element.scrollIntoView({block:"center",inline:"nearest"});
element.focus({preventScroll:true});
element.click();
if(element.isConnected){rememberActionTarget(element);}
"#,
    )
}

pub(crate) fn type_script(
    document_token: &str,
    element_id: &str,
    text: &str,
    replace_existing: bool,
) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "elementId": element_id,
        "text": text,
        "replaceExisting": replace_existing,
    });
    wrap(&format!(
        r#"
const args={arguments};
const element=resolveElement(args.documentToken,args.elementId);
if(!visible(element)){{throw new Error("element_not_visible");}}
element.scrollIntoView({{block:"center",inline:"nearest"}});
element.focus({{preventScroll:true}});
if(element instanceof HTMLInputElement||element instanceof HTMLTextAreaElement){{
  if(element.disabled||element.readOnly||element.getAttribute("aria-disabled")==="true"||(element instanceof HTMLInputElement&&["button","checkbox","file","hidden","image","radio","reset","submit"].includes(String(element.type||"").toLowerCase()))){{throw new Error("element_not_editable");}}
  const next=args.replaceExisting?args.text:String(element.value)+args.text;
  element.value=next;
}}else if(element.isContentEditable){{
  element.textContent=args.replaceExisting?args.text:String(element.textContent||"")+args.text;
}}else{{throw new Error("element_not_editable");}}
element.dispatchEvent(new InputEvent("input",{{bubbles:true,inputType:"insertText",data:args.text}}));
element.dispatchEvent(new Event("change",{{bubbles:true}}));
if(element.isConnected){{rememberActionTarget(element);}}
return {{page:pageMeta(),acted:true}};
"#
    ))
}

pub(crate) fn click_point_script(document_token: &str, point: BackendVisualPoint) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "xPx": point.x_px,
        "yPx": point.y_px,
        "viewportWidthPx": point.viewport_width_px,
        "viewportHeightPx": point.viewport_height_px,
        "deviceScaleMilli": point.device_scale_milli,
        "scrollXPx": point.scroll_x_px,
        "scrollYPx": point.scroll_y_px,
    });
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
const current=pageMeta();
if(current.viewport_width_px!==args.viewportWidthPx||current.viewport_height_px!==args.viewportHeightPx||current.device_scale_milli!==args.deviceScaleMilli||current.scroll_x_px!==args.scrollXPx||current.scroll_y_px!==args.scrollYPx){{throw new Error("visual_state_changed");}}
if(!Number.isInteger(args.xPx)||!Number.isInteger(args.yPx)||args.xPx<0||args.yPx<0||args.xPx>=innerWidth||args.yPx>=innerHeight){{throw new Error("point_outside_viewport");}}
const hit=document.elementFromPoint(args.xPx,args.yPx);
if(!(hit instanceof Element)||!visible(hit)){{throw new Error("point_target_missing");}}
const target=hit.closest("button,a[href],input,select,textarea,[role='button'],[role='link'],[tabindex]")||hit;
const clickLabel=target.closest("label");
const clickControl=clickLabel instanceof HTMLLabelElement?clickLabel.control:target;
if(!(target instanceof HTMLElement)||target.matches(":disabled")||target.getAttribute("aria-disabled")==="true"||(clickControl instanceof HTMLInputElement&&String(clickControl.type||"").toLowerCase()==="file")||typeof target.click!=="function"){{throw new Error("element_not_clickable");}}
target.focus({{preventScroll:true}});
target.click();
if(target.isConnected){{rememberActionTarget(target);}}
return {{page:pageMeta(),acted:true}};
"#
    ))
}

pub(crate) fn type_at_point_script(
    document_token: &str,
    point: BackendVisualPoint,
    text: &str,
    replace_existing: bool,
) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "xPx": point.x_px,
        "yPx": point.y_px,
        "viewportWidthPx": point.viewport_width_px,
        "viewportHeightPx": point.viewport_height_px,
        "deviceScaleMilli": point.device_scale_milli,
        "scrollXPx": point.scroll_x_px,
        "scrollYPx": point.scroll_y_px,
        "text": text,
        "replaceExisting": replace_existing,
    });
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
const current=pageMeta();
if(current.viewport_width_px!==args.viewportWidthPx||current.viewport_height_px!==args.viewportHeightPx||current.device_scale_milli!==args.deviceScaleMilli||current.scroll_x_px!==args.scrollXPx||current.scroll_y_px!==args.scrollYPx){{throw new Error("visual_state_changed");}}
if(!Number.isInteger(args.xPx)||!Number.isInteger(args.yPx)||args.xPx<0||args.yPx<0||args.xPx>=innerWidth||args.yPx>=innerHeight){{throw new Error("point_outside_viewport");}}
const hit=document.elementFromPoint(args.xPx,args.yPx);
if(!(hit instanceof Element)||!visible(hit)){{throw new Error("point_target_missing");}}
const element=hit.closest("input,textarea,[contenteditable='true'],[contenteditable='']")||hit;
if(!(element instanceof HTMLElement)||!visible(element)||element.getAttribute("aria-disabled")==="true"){{throw new Error("element_not_editable");}}
element.focus({{preventScroll:true}});
if(element instanceof HTMLInputElement||element instanceof HTMLTextAreaElement){{
  if(element.disabled||element.readOnly||["button","checkbox","file","hidden","image","radio","reset","submit"].includes(String(element.type||"").toLowerCase())){{throw new Error("element_not_editable");}}
  element.value=args.replaceExisting?args.text:String(element.value)+args.text;
}}else if(element.isContentEditable){{
  element.textContent=args.replaceExisting?args.text:String(element.textContent||"")+args.text;
}}else{{throw new Error("element_not_editable");}}
element.dispatchEvent(new InputEvent("input",{{bubbles:true,inputType:"insertText",data:args.text}}));
element.dispatchEvent(new Event("change",{{bubbles:true}}));
if(element.isConnected){{rememberActionTarget(element);}}
return {{page:pageMeta(),acted:true}};
"#
    ))
}

pub(crate) fn select_script(document_token: &str, element_id: &str, value: &str) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "elementId": element_id,
        "value": value,
    });
    wrap(&format!(
        r#"
const args={arguments};
const element=resolveElement(args.documentToken,args.elementId);
if(!(element instanceof HTMLSelectElement)||element.disabled||element.getAttribute("aria-disabled")==="true"){{throw new Error("element_not_editable");}}
if(!Array.from(element.options).some((option)=>option.value===args.value)){{throw new Error("select_value_missing");}}
element.value=args.value;
element.dispatchEvent(new Event("input",{{bubbles:true}}));
element.dispatchEvent(new Event("change",{{bubbles:true}}));
if(element.isConnected){{rememberActionTarget(element);}}
return {{page:pageMeta(),acted:true}};
"#
    ))
}

pub(crate) fn scroll_script(document_token: &str, delta_x_px: i32, delta_y_px: i32) -> String {
    let arguments = json!({
        "documentToken": document_token,
        "deltaX": delta_x_px,
        "deltaY": delta_y_px,
    });
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
scrollBy({{left:args.deltaX,top:args.deltaY,behavior:"instant"}});
return {{page:pageMeta(),acted:true}};
"#
    ))
}

pub(crate) fn press_script(document_token: &str, key: &str) -> String {
    let arguments = json!({"documentToken": document_token, "key": key});
    wrap(&format!(
        r#"
const args={arguments};
if(args.documentToken!==state.token){{throw new Error("stale_document");}}
const target=resolveLastActionTarget();
const options={{key:args.key,bubbles:true,cancelable:true}};
const proceed=target.dispatchEvent(new KeyboardEvent("keydown",options));
if(proceed){{
  const textControl=target instanceof HTMLInputElement||target instanceof HTMLTextAreaElement;
  if(textControl&&["Backspace","Delete","Home","End","ArrowLeft","ArrowRight"].includes(args.key)){{
    const value=String(target.value);
    let start=target.selectionStart??value.length;
    let end=target.selectionEnd??start;
    if(args.key==="Backspace"){{if(start===end&&start>0){{start-=1;}}target.setRangeText("",start,end,"end");}}
    else if(args.key==="Delete"){{if(start===end&&end<value.length){{end+=1;}}target.setRangeText("",start,end,"end");}}
    else{{
      const next=args.key==="Home"?0:args.key==="End"?value.length:args.key==="ArrowLeft"?Math.max(0,start-1):Math.min(value.length,end+1);
      target.setSelectionRange(next,next);
    }}
    if(args.key==="Backspace"||args.key==="Delete"){{target.dispatchEvent(new InputEvent("input",{{bubbles:true,inputType:"deleteContentBackward"}}));}}
  }}else if(args.key==="Tab"){{
    const focusable=Array.from(document.getElementsByTagName("*")).filter((element)=>visible(element)&&!element.matches(":disabled")&&element.tabIndex>=0).slice(0,512);
    const current=focusable.indexOf(target);
    focusable[(current+1+focusable.length)%focusable.length]?.focus();
  }}else if(args.key==="Enter"){{
    if(target instanceof HTMLButtonElement||(target instanceof HTMLInputElement&&["button","submit"].includes(target.type))){{target.click();}}
    else if(target instanceof HTMLInputElement&&target.form){{target.form.requestSubmit();}}
  }}else if(args.key==="PageDown"){{scrollBy({{top:Math.max(1,innerHeight)*0.9,behavior:"instant"}});}}
  else if(args.key==="PageUp"){{scrollBy({{top:-Math.max(1,innerHeight)*0.9,behavior:"instant"}});}}
  else if(args.key==="Home"&&!(target instanceof HTMLInputElement||target instanceof HTMLTextAreaElement)){{scrollTo({{top:0,behavior:"instant"}});}}
  else if(args.key==="End"&&!(target instanceof HTMLInputElement||target instanceof HTMLTextAreaElement)){{scrollTo({{top:document.documentElement.scrollHeight,behavior:"instant"}});}}
  else if(args.key==="ArrowDown"){{scrollBy({{top:40,behavior:"instant"}});}}
  else if(args.key==="ArrowUp"){{scrollBy({{top:-40,behavior:"instant"}});}}
  else if(args.key==="ArrowRight"){{scrollBy({{left:40,behavior:"instant"}});}}
  else if(args.key==="ArrowLeft"){{scrollBy({{left:-40,behavior:"instant"}});}}
  else if(args.key==="Escape"&&target instanceof HTMLElement){{target.blur();}}
}}
target.dispatchEvent(new KeyboardEvent("keyup",options));
return {{page:pageMeta(),acted:true}};
"#
    ))
}

fn action_script(document_token: &str, element_id: &str, operation: &str) -> String {
    let arguments = json!({"documentToken": document_token, "elementId": element_id});
    wrap(&format!(
        "const args={arguments};const element=resolveElement(args.documentToken,args.elementId);{operation}return {{page:pageMeta(),acted:true}};"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visual_point(x_px: u32, y_px: u32) -> BackendVisualPoint {
        BackendVisualPoint {
            x_px,
            y_px,
            viewport_width_px: 800,
            viewport_height_px: 600,
            device_scale_milli: 1_000,
            scroll_x_px: 0,
            scroll_y_px: 0,
        }
    }

    #[test]
    fn dynamic_text_is_json_encoded_and_never_spliced_as_script() {
        let hostile = "x\");globalThis.pwned=true;//\n\u{2028}<script>";
        let script = type_script("doc-safe", "el-safe", hostile, true);
        let encoded = serde_json::to_string(hostile).expect("JSON string");
        assert!(script.contains(&encoded));
        assert!(!script.contains("const args=x"));

        let find = find_script("doc-safe", hostile, Some("button"), false, 3);
        assert!(find.contains(&encoded));
    }

    #[test]
    fn scripts_are_fixed_primitives_without_selector_input() {
        for script in [
            meta_script(),
            challenge_signal_script("doc-safe"),
            observe_script(16, 4_096),
            find_script("doc-safe", "Submit", Some("button"), true, 2),
            dom_source_script("doc-safe", 65_536),
            click_script("doc-safe", "el-safe"),
            click_point_script("doc-safe", visual_point(10, 20)),
            type_at_point_script("doc-safe", visual_point(10, 20), "safe", true),
            select_script("doc-safe", "el-safe", "approved"),
            scroll_script("doc-safe", 0, 400),
            press_script("doc-safe", "Enter"),
        ] {
            assert!(script.starts_with("(()=>{try{"));
            assert!(script.contains("JSON.stringify({ok:true,data})"));
            assert!(!script.contains("eval("));
            assert!(!script.contains("new Function"));
        }
    }

    #[test]
    fn observe_is_bounded_in_projection_and_dom_scan() {
        let script = observe_script(128, 65_536);
        assert!(script.contains("\"maximumNodes\":128"));
        assert!(script.contains("\"maximumScannedElements\":4096"));
        assert!(script.contains("\"maximumTextChars\":65536"));
    }

    #[test]
    fn document_state_is_replaced_when_navigation_replaces_document() {
        let script = meta_script();
        assert!(script.contains("existing&&existing.document===document"));
        assert!(script.contains("token:makeToken()"));
    }

    #[test]
    fn challenge_detection_is_fixed_bounded_and_never_attempts_a_solution() {
        let script = challenge_signal_script("doc-safe");
        assert!(script.contains("getElementsByTagName(\"iframe\")"));
        assert!(script.contains(".slice(0,256)"));
        assert!(script.contains("google.com/recaptcha"));
        assert!(script.contains("hcaptcha.com"));
        assert!(script.contains("challenges.cloudflare.com"));
        assert!(script.contains("return {page:pageMeta(),detected}"));
        for forbidden in [".click()", "dispatchEvent", "SendInput", "bringToFront"] {
            assert!(!script.contains(forbidden));
        }
    }

    #[test]
    fn point_actions_remain_screenshot_bound_dom_fallbacks() {
        let click = click_point_script("doc-safe", visual_point(10, 20));
        let typed = type_at_point_script("doc-safe", visual_point(10, 20), "safe", true);
        for script in [&click, &typed] {
            assert!(script.contains("document.elementFromPoint"));
            for forbidden in [
                "SendInput",
                "SetForegroundWindow",
                "BringWindowToTop",
                "Input.dispatch",
                "bringToFront",
            ] {
                assert!(!script.contains(forbidden));
            }
        }
        assert!(click.contains("target.click()"));
        assert!(typed.contains("new InputEvent(\"input\""));
    }

    #[test]
    fn semantic_targets_fail_closed_after_dom_or_target_drift() {
        let find = find_script("doc-safe", "Submit", Some("button"), true, 2);
        assert!(find.contains("new MutationObserver"));
        assert!(find.contains("mutationRevision"));
        assert!(find.contains("targetFingerprint"));
        assert!(find.contains("targetHandlers"));
        assert!(find.contains("recordIsCurrent"));
        assert!(!find.contains("location.search"));
        assert!(!find.contains("document.cookie"));

        for script in [
            click_script("doc-safe", "el-safe"),
            type_script("doc-safe", "el-safe", "safe", true),
            select_script("doc-safe", "el-safe", "approved"),
        ] {
            assert!(script.contains("resolveElement"));
            assert!(script.contains("rememberActionTarget"));
        }
        let press = press_script("doc-safe", "Enter");
        assert!(press.contains("resolveLastActionTarget"));
        assert!(!press.contains("document.activeElement instanceof Element?"));
    }

    #[test]
    fn actions_reject_disabled_and_file_input_targets() {
        for script in [
            click_script("doc-safe", "el-safe"),
            click_point_script("doc-safe", visual_point(10, 20)),
        ] {
            assert!(script.contains("aria-disabled"));
            assert!(script.contains("closest(\"label\")"));
            assert!(script.contains("HTMLInputElement"));
            assert!(script.contains("===\"file\""));
        }
        for script in [
            type_script("doc-safe", "el-safe", "safe", true),
            type_at_point_script("doc-safe", visual_point(10, 20), "safe", true),
            select_script("doc-safe", "el-safe", "approved"),
        ] {
            assert!(script.contains("aria-disabled"));
        }
    }

    #[test]
    fn dom_source_is_bounded_and_removes_active_and_serialized_secrets() {
        let script = dom_source_script("doc-safe", 65_536);
        assert!(script.contains("script,style,noscript,template,meta"));
        assert!(script.contains("safeAttributeNames=new Set"));
        assert!(script.contains("aria-label"));
        assert!(script.contains("authorization|cookie|set-cookie"));
        assert!(script.contains("sensitiveAssignment"));
        assert!(script.contains("sensitiveScheme"));
        assert!(script.contains("compactToken"));
        assert!(script.contains("textContent=\"\""));
        assert!(script.contains("createTreeWalker(root,NodeFilter.SHOW_TEXT)"));
        assert!(script.contains("TextEncoder"));
        assert!(script.contains("Math.min(65_536"));
        assert!(script.contains("encoded.byteLength>limit"));
        assert!(script.contains("throw new Error(\"source_too_large\")"));
        assert!(!script.contains("encoded.slice("));
        assert!(!script.contains("TextDecoder"));
        assert!(!script.contains("querySelector(args"));
    }

    #[test]
    fn dom_source_never_presents_a_truncated_utf8_snapshot_as_complete() {
        let script = dom_source_script("doc-safe", 65_536);
        assert!(script.contains("new TextEncoder().encode(root.outerHTML)"));
        assert!(script.contains("if(encoded.byteLength>limit)"));
        assert!(script.contains("return {page:pageMeta(),html:root.outerHTML}"));
        assert!(script.contains("\"source_too_large\""));
    }

    #[test]
    fn dom_source_uses_a_strict_non_url_attribute_allowlist() {
        let script = dom_source_script("doc-safe", 65_536);
        let allowlist_start = script
            .find("safeAttributeNames=new Set([")
            .expect("attribute allowlist");
        let allowlist_end = script[allowlist_start..]
            .find("]);\n")
            .map(|offset| allowlist_start + offset)
            .expect("attribute allowlist terminator");
        let allowlist = &script[allowlist_start..allowlist_end];
        for allowed in [
            "id",
            "class",
            "role",
            "title",
            "alt",
            "aria-label",
            "aria-labelledby",
            "aria-describedby",
            "name",
            "type",
        ] {
            assert!(allowlist.contains(&format!("\"{allowed}\"")));
        }
        for denied in [
            "href",
            "src",
            "srcset",
            "action",
            "formaction",
            "poster",
            "style",
            "data-csrf",
            "data-api-key",
            "onclick",
            "srcdoc",
            "value",
            "checked",
            "selected",
        ] {
            assert!(!allowlist.contains(&format!("\"{denied}\"")));
        }
    }

    #[test]
    fn dom_source_redaction_contract_covers_fixture_secret_shapes() {
        let script = dom_source_script("doc-safe", 65_536);
        for fixture in [
            "https://signed.example/confirm?token=secret",
            "csrf-123456789",
            "api-secret-123456789",
            "Authorization: Bearer abcdefghijklmnop",
            "Cookie: SID=secret-value",
            "session-cookie-123456789",
            "password=hunter2",
            "key=value",
        ] {
            assert!(!script.contains(fixture));
        }
        assert!(script.contains("[redacted]"));
        assert!(script.contains("urlValue"));
        assert!(script.contains("sensitiveName"));
    }

    #[test]
    fn visual_point_text_is_json_encoded_and_coordinates_are_typed() {
        let hostile = "x\");globalThis.pwned=true;//";
        let script = type_at_point_script("doc-safe", visual_point(12, 34), hostile, false);
        assert!(script.contains(&serde_json::to_string(hostile).expect("JSON string")));
        assert!(script.contains("\"xPx\":12"));
        assert!(script.contains("\"yPx\":34"));
        assert!(!script.contains("querySelector(args"));
    }
}
