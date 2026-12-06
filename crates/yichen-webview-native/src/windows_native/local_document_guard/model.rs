//! Fixed model operations on the isolated, already-qualified document only.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, ICoreWebView2, ICoreWebView2Controller,
};
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler};
use windows::Win32::{
    Foundation::RECT,
    System::Com::{IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET},
    UI::Shell::SHCreateMemStream,
};
use windows::core::{BOOL, HSTRING};

use super::{LocalDocumentView, Navigation, Phase, pwstr, same_document};

const MAX_OBSERVATION_BYTES: usize = 32 * 1024;
const MAX_PNG_BYTES: usize = 1024 * 1024;
const MAX_ELEMENTS: usize = 24;
const MAX_DIMENSION: i32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalDocumentModelError {
    Unavailable,
    Stale,
    Invalid,
    SensitiveViewport,
    OutcomeUnknown,
}

impl LocalDocumentModelError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "browser.document_model_unavailable",
            Self::Stale => "browser.document_observation_stale",
            Self::Invalid => "browser.document_model_invalid",
            Self::SensitiveViewport => "browser.document_sensitive_viewport",
            Self::OutcomeUnknown => "browser.document_action_outcome_unknown",
        }
    }
}

#[derive(Clone)]
pub struct LocalDocumentStamp {
    navigation: Weak<Navigation>,
    id: u64,
    source: String,
}

pub struct LocalDocumentModel {
    stamp: LocalDocumentStamp,
    context: i64,
    nonce: String,
    element_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalDocumentModelAction {
    Click { target: usize },
    Scroll { delta_y: i32 },
}

pub struct LocalDocumentModelElement {
    pub target: usize,
    pub role: &'static str,
    pub label: String,
    pub bounds: [u32; 4],
}

pub struct LocalDocumentModelObservation {
    pub title: String,
    pub text: String,
    pub truncated: bool,
    pub viewport: [u32; 2],
    pub elements: Vec<LocalDocumentModelElement>,
}

type ModelResult<T> = Result<T, LocalDocumentModelError>;
use LocalDocumentModelError::{Invalid, OutcomeUnknown, SensitiveViewport, Stale, Unavailable};

#[derive(Clone)]
struct Fence {
    core: ICoreWebView2,
    stamp: LocalDocumentStamp,
    current: Rc<dyn Fn() -> bool>,
}

impl Fence {
    fn check(&self) -> ModelResult<()> {
        if !(self.current)()
            || !self.stamp.navigation.upgrade().is_some_and(|nav| {
                nav.phase.get() == Phase::Ready && nav.id.get() == Some(self.stamp.id)
            })
            || !pwstr(|out| unsafe { self.core.Source(out) })
                .is_ok_and(|source| source == self.stamp.source)
        {
            return Err(Stale);
        }
        Ok(())
    }

    fn call(
        &self,
        method: Method,
        args: Value,
        dispatched: bool,
        callback: impl FnOnce(ModelResult<Value>) + 'static,
    ) {
        if let Err(error) = self.check() {
            callback(Err(error));
            return;
        }
        let fence = self.clone();
        let callback = Rc::new(RefCell::new(Some(callback)));
        let pending = Rc::clone(&callback);
        let fallback = if dispatched {
            OutcomeUnknown
        } else {
            Unavailable
        };
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
                let result = if fence.check().is_err() {
                    Err(if dispatched { OutcomeUnknown } else { Stale })
                } else if status.is_err() || json.len() > MAX_OBSERVATION_BYTES {
                    Err(fallback)
                } else {
                    serde_json::from_str(&json).map_err(|_| fallback)
                };
                let completion = pending.borrow_mut().take();
                if let Some(complete) = completion {
                    complete(result);
                }
                Ok(())
            }));
        // The controller and fixed method are selected here, never by the document or model.
        if unsafe {
            self.core.CallDevToolsProtocolMethod(
                &HSTRING::from(method.name()),
                &HSTRING::from(args.to_string()),
                &handler,
            )
        }
        .is_err()
        {
            let completion = callback.borrow_mut().take();
            if let Some(complete) = completion {
                complete(Err(fallback));
            }
        }
    }

    fn evaluate(
        &self,
        context: i64,
        expression: String,
        dispatched: bool,
        callback: impl FnOnce(ModelResult<Value>) + 'static,
    ) {
        let fallback = if dispatched {
            OutcomeUnknown
        } else {
            Unavailable
        };
        self.call(
            Method::Evaluate,
            json!({"contextId": context, "expression": expression,
            "returnByValue": true, "awaitPromise": false, "silent": true, "userGesture": false,
            "allowUnsafeEvalBlockedByCSP": false, "disableBreaks": true, "timeout": 750}),
            dispatched,
            move |response| {
                callback(response.and_then(|response| {
                    if response.get("exceptionDetails").is_some() {
                        return Err(fallback);
                    }
                    response.pointer("/result/value").cloned().ok_or(fallback)
                }))
            },
        );
    }
}

enum Method {
    FrameTree,
    Isolate,
    Evaluate,
}
impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::FrameTree => "Page.getFrameTree",
            Self::Isolate => "Page.createIsolatedWorld",
            Self::Evaluate => "Runtime.evaluate",
        }
    }
}

impl LocalDocumentView {
    pub fn model_stamp(&self) -> ModelResult<LocalDocumentStamp> {
        if !self.ready() {
            return Err(Unavailable);
        }
        let core = unsafe { self.controller.0.CoreWebView2() }.map_err(|_| Unavailable)?;
        let source = pwstr(|out| unsafe { core.Source(out) }).map_err(|_| Unavailable)?;
        if !same_document(&source, &self.author_source) {
            return Err(Stale);
        }
        Ok(LocalDocumentStamp {
            navigation: Rc::downgrade(&self.navigation),
            id: self.navigation.id.get().ok_or(Unavailable)?,
            source,
        })
    }

    fn model_fence(
        &self,
        stamp: &LocalDocumentStamp,
        current: impl Fn() -> bool + 'static,
    ) -> ModelResult<Fence> {
        if !stamp
            .navigation
            .upgrade()
            .is_some_and(|nav| Rc::ptr_eq(&nav, &self.navigation))
        {
            return Err(Stale);
        }
        let core = unsafe { self.controller.0.CoreWebView2() }.map_err(|_| Unavailable)?;
        let fence = Fence {
            core,
            stamp: stamp.clone(),
            current: Rc::new(current),
        };
        fence.check()?;
        Ok(fence)
    }

    pub fn model_observe(
        &self,
        stamp: LocalDocumentStamp,
        nonce: String,
        current: impl Fn() -> bool + 'static,
        callback: impl FnOnce(ModelResult<(LocalDocumentModel, LocalDocumentModelObservation)>)
        + 'static,
    ) -> ModelResult<()> {
        if !lower_hex(&nonce, 32) {
            return Err(Invalid);
        }
        let fence = self.model_fence(&stamp, current)?;
        let next = fence.clone();
        fence.call(Method::FrameTree, json!({}), false, move |response| {
            let frame = match response.and_then(|tree| frame_id(&tree, &stamp.source)) {
                Ok(value) => value,
                Err(error) => {
                    callback(Err(error));
                    return;
                }
            };
            let check = next.clone();
            next.call(
                Method::Isolate,
                json!({"frameId": frame, "worldName": "yichen-local-document-model",
                "grantUniveralAccess": false}),
                false,
                move |response| {
                    let Some(context) = response
                        .ok()
                        .and_then(|value| value.get("executionContextId")?.as_i64())
                        .filter(|value| *value > 0)
                    else {
                        callback(Err(Unavailable));
                        return;
                    };
                    let expression =
                        format!("({OBSERVE})({}, {})", json!(stamp.source), json!(nonce));
                    check.evaluate(context, expression, false, move |response| {
                        callback(response.and_then(|result| {
                            let observation = observation(&result)?;
                            Ok((
                                LocalDocumentModel {
                                    stamp,
                                    context,
                                    nonce,
                                    element_count: observation.elements.len(),
                                },
                                observation,
                            ))
                        }));
                    });
                },
            );
        });
        Ok(())
    }

    pub fn model_act(
        &self,
        model: &LocalDocumentModel,
        action: LocalDocumentModelAction,
        current: impl Fn() -> bool + 'static,
        started: impl FnOnce() -> bool,
        callback: impl FnOnce(ModelResult<()>) + 'static,
    ) -> ModelResult<()> {
        let operation = match action {
            LocalDocumentModelAction::Click { target } if target < model.element_count => {
                json!(["click", target])
            }
            LocalDocumentModelAction::Scroll { delta_y }
                if delta_y != 0 && (-1200..=1200).contains(&delta_y) =>
            {
                json!(["scroll", delta_y])
            }
            _ => return Err(Invalid),
        };
        let fence = self.model_fence(&model.stamp, current)?;
        let expression = operation_expression(&model.stamp.source, &model.nonce, operation);
        if !started() {
            return Err(Stale);
        }
        fence.evaluate(model.context, expression, true, move |response| {
            callback(response.and_then(|value| match value.as_str() {
                Some("applied") => Ok(()),
                Some("stale") => Err(Stale),
                _ => Err(OutcomeUnknown),
            }))
        });
        Ok(())
    }

    pub fn model_capture(
        &self,
        model: &LocalDocumentModel,
        current: impl Fn() -> bool + 'static,
        callback: impl FnOnce(ModelResult<Vec<u8>>) + 'static,
    ) -> ModelResult<()> {
        let fence = self.model_fence(&model.stamp, current)?;
        let controller = self.controller.0.clone();
        let context = model.context;
        let expression =
            operation_expression(&model.stamp.source, &model.nonce, json!(["capture"]));
        let next = fence.clone();
        let bounds = capture_bounds(&controller)?;
        fence.evaluate(context, expression.clone(), false, move |response| {
            if let Err(error) = checked_viewport(response) {
                callback(Err(error));
                return;
            }
            if next.check().is_err() || capture_bounds(&controller) != Ok(bounds) {
                callback(Err(Stale));
                return;
            }
            let finished = next.clone();
            capture_png(&next.core, move |capture| {
                let bytes = match capture {
                    Ok(bytes)
                        if finished.check().is_ok()
                            && capture_bounds(&controller) == Ok(bounds) =>
                    {
                        bytes
                    }
                    Ok(_) => {
                        callback(Err(Stale));
                        return;
                    }
                    Err(error) => {
                        callback(Err(error));
                        return;
                    }
                };
                finished.evaluate(context, expression, false, move |response| {
                    callback(checked_viewport(response).map(|()| bytes))
                });
            });
        });
        Ok(())
    }
}

fn frame_id(response: &Value, source: &str) -> ModelResult<String> {
    let tree = response.get("frameTree").ok_or(Unavailable)?;
    if !tree
        .get("childFrames")
        .is_none_or(|frames| frames.as_array().is_some_and(Vec::is_empty))
    {
        return Err(Unavailable);
    }
    let url = tree
        .pointer("/frame/url")
        .and_then(Value::as_str)
        .ok_or(Unavailable)?;
    if !same_document(source, url) {
        return Err(Stale);
    }
    tree.pointer("/frame/id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_')
        })
        .map(str::to_owned)
        .ok_or(Unavailable)
}

fn lower_hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

fn observation(value: &Value) -> ModelResult<LocalDocumentModelObservation> {
    let text = |key, limit| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| text.len() <= limit)
            .map(str::to_owned)
            .ok_or(Unavailable)
    };
    let viewport = dimensions::<2>(value.get("viewport").ok_or(Unavailable)?)?;
    if viewport.contains(&0) {
        return Err(Unavailable);
    }
    let controls = value
        .get("elements")
        .and_then(Value::as_array)
        .filter(|items| items.len() <= MAX_ELEMENTS)
        .ok_or(Unavailable)?;
    let elements = controls
        .iter()
        .enumerate()
        .map(|(target, item)| {
            let bounds = dimensions::<4>(item.get("bounds").ok_or(Unavailable)?)?;
            if bounds[2] == 0
                || bounds[3] == 0
                || bounds[0] + bounds[2] > viewport[0]
                || bounds[1] + bounds[3] > viewport[1]
            {
                return Err(Unavailable);
            }
            let role = match item.get("role").and_then(Value::as_str) {
                Some("button") => "button",
                Some("checkbox") => "checkbox",
                Some("radio") => "radio",
                _ => return Err(Unavailable),
            };
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .filter(|label| label.len() <= 640)
                .ok_or(Unavailable)?
                .to_owned();
            Ok(LocalDocumentModelElement {
                target,
                role,
                label,
                bounds,
            })
        })
        .collect::<ModelResult<Vec<_>>>()?;
    Ok(LocalDocumentModelObservation {
        title: text("title", 640)?,
        text: text("text", 16_000)?,
        truncated: value
            .get("truncated")
            .and_then(Value::as_bool)
            .ok_or(Unavailable)?,
        viewport,
        elements,
    })
}

fn dimensions<const N: usize>(value: &Value) -> ModelResult<[u32; N]> {
    let values = value
        .as_array()
        .filter(|values| values.len() == N)
        .ok_or(Unavailable)?;
    let mut result = [0; N];
    for (out, item) in result.iter_mut().zip(values) {
        *out = item
            .as_u64()
            .filter(|n| *n <= u64::from(MAX_DIMENSION as u32))
            .ok_or(Unavailable)? as u32;
    }
    Ok(result)
}

fn operation_expression(source: &str, nonce: &str, operation: Value) -> String {
    format!(
        "({OPERATE})({}, {}, {operation})",
        json!(source),
        json!(nonce)
    )
}

fn checked_viewport(result: ModelResult<Value>) -> ModelResult<()> {
    match result?.as_str() {
        Some("ready") => Ok(()),
        Some("sensitive") => Err(SensitiveViewport),
        Some("stale") => Err(Stale),
        _ => Err(Unavailable),
    }
}

fn capture_bounds(controller: &ICoreWebView2Controller) -> ModelResult<RECT> {
    let mut bounds = RECT::default();
    let mut visible = BOOL::from(false);
    unsafe {
        controller
            .Bounds(&mut bounds)
            .and_then(|()| controller.IsVisible(&mut visible))
    }
    .map_err(|_| Unavailable)?;
    if !visible.as_bool()
        || !bounds
            .right
            .checked_sub(bounds.left)
            .is_some_and(|width| (1..=MAX_DIMENSION).contains(&width))
        || !bounds
            .bottom
            .checked_sub(bounds.top)
            .is_some_and(|height| (1..=MAX_DIMENSION).contains(&height))
    {
        return Err(Unavailable);
    }
    Ok(bounds)
}

fn capture_png(core: &ICoreWebView2, callback: impl FnOnce(ModelResult<Vec<u8>>) + 'static) {
    let Some(stream) = (unsafe { SHCreateMemStream(None) }) else {
        callback(Err(Unavailable));
        return;
    };
    let reader = stream.clone();
    let callback = Rc::new(RefCell::new(Some(callback)));
    let pending = Rc::clone(&callback);
    let complete = CapturePreviewCompletedHandler::create(Box::new(move |status| {
        let callback = pending.borrow_mut().take();
        if let Some(callback) = callback {
            callback(
                status
                    .map_err(|_| Unavailable)
                    .and_then(|()| read_png(&reader)),
            );
        }
        Ok(())
    }));
    if unsafe {
        core.CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &complete,
        )
    }
    .is_err()
    {
        let complete = callback.borrow_mut().take();
        if let Some(complete) = complete {
            complete(Err(Unavailable));
        }
    }
}

fn read_png(stream: &IStream) -> ModelResult<Vec<u8>> {
    let mut stat = STATSTG::default();
    unsafe {
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .and_then(|()| stream.Seek(0, STREAM_SEEK_SET, None))
    }
    .map_err(|_| Unavailable)?;
    let len = usize::try_from(stat.cbSize)
        .ok()
        .filter(|size| (33..=MAX_PNG_BYTES).contains(size))
        .ok_or(Unavailable)?;
    let mut data = vec![0; len];
    let mut read = 0;
    unsafe { stream.Read(data.as_mut_ptr().cast(), len as u32, Some(&mut read)) }
        .ok()
        .map_err(|_| Unavailable)?;
    if read as usize != len || !valid_png_header(&data) {
        return Err(Unavailable);
    }
    Ok(data)
}

fn valid_png_header(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
        && [16, 20].into_iter().all(|start| {
            data.get(start..start + 4)
                .and_then(|bytes| bytes.try_into().ok())
                .map(u32::from_be_bytes)
                .is_some_and(|value| (1..=MAX_DIMENSION as u32).contains(&value))
        })
}

// Only the isolated world keeps node references and the native nonce. The page
// controls DOM content, never the observation ID or action target lookup.
const OBSERVE: &str = r#"(source, nonce) => {
  if (location.href !== source || window !== top || !document.body) return null;
  const old = globalThis.__yichenLocalDocument;
  if (old) old.observer.disconnect();
  const viewport = [innerWidth, innerHeight];
  if (viewport.some(n => !Number.isInteger(n) || n < 1 || n > 2048)) return null;
  const trim = (s, n) => String(s || '').slice(0, n).replace(/[\x00-\x1f\x7f]/g, ' ').trim();
  const rect = e => {
    if (!e.isConnected || e.closest('[hidden],[inert],[aria-hidden="true"]')) return null;
    const s = getComputedStyle(e);
    if (s.display === 'none' || s.visibility !== 'visible' || s.opacity === '0') return null;
    const r = e.getBoundingClientRect();
    const x = Math.max(0, Math.ceil(r.left)), y = Math.max(0, Math.ceil(r.top));
    const w = Math.min(innerWidth, Math.floor(r.right)) - x;
    const h = Math.min(innerHeight, Math.floor(r.bottom)) - y;
    return w > 0 && h > 0 ? [x, y, w, h] : null;
  };
  const role = e => {
    if (e.disabled || e.closest('[aria-disabled="true"]')) return null;
    if (e instanceof HTMLButtonElement && e.type === 'button') return 'button';
    if (e instanceof HTMLInputElement && ['button', 'checkbox', 'radio'].includes(e.type)) return e.type;
    return null;
  };
  const hit = (e, [x, y, w, h]) => {
    const at = document.elementFromPoint(x + w / 2, y + h / 2);
    return !!at && (at === e || e.contains(at));
  };
  const nodes = [], elements = [], words = [];
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
  let textLeft = 4000, node = walker.currentNode, walked = 0, truncated = false, sensitive = false;
  for (; node && walked < 1024; node = walker.nextNode(), walked++) {
    if (node.nodeType === Node.ELEMENT_NODE) {
      const bounds = rect(node);
      if (!bounds) continue;
      if ((node instanceof HTMLInputElement && (node.type === 'password' ||
            !['button','checkbox','radio','submit','reset'].includes(node.type) && node.value.length > 0)) ||
          (node instanceof HTMLTextAreaElement && node.value.length > 0) || node.isContentEditable) sensitive = true;
      const candidate = role(node);
      if (candidate && hit(node, bounds)) {
        if (nodes.length >= 24) { truncated = true; continue; }
        const label = trim(node.getAttribute('aria-label') || node.getAttribute('title') ||
          (node instanceof HTMLInputElement ? (node.type === 'button' ? node.getAttribute('value') : '') : node.textContent), 128);
        nodes.push({ node, role: candidate, bounds });
        elements.push({ role: candidate, label, bounds });
      }
    } else {
      const e = node.parentElement;
      if (!e || e.isContentEditable || e.closest('script,style,noscript,template,textarea') || !rect(e)) continue;
      const raw = node.nodeValue || '';
      if (!textLeft) { truncated = true; continue; }
      if (raw.length > textLeft) truncated = true;
      const part = trim(raw, textLeft);
      if (part) { words.push(part); textLeft = Math.max(0, textLeft - part.length - 1); }
    }
  }
  if (node) truncated = sensitive = true;
  const observer = new MutationObserver(() => { state.changed = true; });
  const state = { nonce, source, viewport, scroll: [scrollX, scrollY], nodes, rect, role, hit, observer,
    sensitive, changed: false };
  observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  globalThis.__yichenLocalDocument = state;
  return { title: trim(document.title, 128), text: words.join(' '), truncated, viewport, elements };
}"#;

const OPERATE: &str = r#"(source, nonce, operation) => {
  const state = globalThis.__yichenLocalDocument;
  if (!state || state.nonce !== nonce || state.source !== source || location.href !== source || window !== top) return 'stale';
  if (state.observer.takeRecords().length) state.changed = true;
  if (state.changed || state.viewport[0] !== innerWidth ||
      state.viewport[1] !== innerHeight || state.scroll[0] !== scrollX || state.scroll[1] !== scrollY) return 'stale';
  const [action, arg] = operation;
  if (action === 'capture') {
    if (state.sensitive) return 'sensitive';
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
    let e = walker.currentNode, count = 0;
    for (; e && count < 1024; e = walker.nextNode(), count++) {
      if (state.rect(e) && (e.isContentEditable ||
          e instanceof HTMLInputElement && (e.type === 'password' ||
            !['button','checkbox','radio','submit','reset'].includes(e.type) && e.value.length > 0) ||
          e instanceof HTMLTextAreaElement && e.value.length > 0)) return 'sensitive';
    }
    return e ? 'sensitive' : 'ready';
  }
  if (action === 'click') {
    const target = state.nodes[arg];
    if (!target || state.role(target.node) !== target.role) return 'stale';
    const bounds = state.rect(target.node);
    if (!bounds || bounds.some((v, i) => v !== target.bounds[i]) || !state.hit(target.node, bounds)) return 'stale';
    state.changed = true;
    target.node.click();
    return 'applied';
  }
  if (action === 'scroll' && Number.isInteger(arg) && arg !== 0 && Math.abs(arg) <= 1200) {
    state.changed = true;
    window.scrollBy({ left: 0, top: arg, behavior: 'instant' });
    return 'applied';
  }
  return 'stale';
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_model_discards_foreign_frames_and_out_of_viewport_targets() {
        let url = "yichen-doc://1234567890abcdef1234567890abcdef/report.html";
        let mut frame = json!({"frameTree":{"frame":{"id":"a-b", "url":url}}});
        assert_eq!(frame_id(&frame, url).unwrap(), "a-b");
        assert_eq!(frame_id(&frame, "https://example.invalid"), Err(Stale));
        frame["frameTree"]["childFrames"] = json!([{}]);
        assert_eq!(frame_id(&frame, url), Err(Unavailable));
        let mut result = json!({"title":"Example", "text":"Untrusted", "truncated":false,
            "viewport":[300,200], "elements":[{"role":"button", "label":"Run", "target":99, "bounds":[0,0,100,50]}]});
        assert_eq!(observation(&result).unwrap().elements[0].target, 0);
        result["elements"][0]["bounds"] = json!([299, 0, 100, 50]);
        assert!(observation(&result).is_err());
    }

    #[test]
    fn document_model_requires_bounded_png_and_never_accepts_sensitive_readback() {
        let mut header = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        header.extend_from_slice(&1024_u32.to_be_bytes());
        header.extend_from_slice(&768_u32.to_be_bytes());
        assert!(valid_png_header(&header));
        header[16..20].copy_from_slice(&2049_u32.to_be_bytes());
        assert!(!valid_png_header(&header));
        assert_eq!(
            checked_viewport(Ok(json!("sensitive"))),
            Err(SensitiveViewport)
        );
        assert_eq!(checked_viewport(Ok(json!("stale"))), Err(Stale));
    }
}
