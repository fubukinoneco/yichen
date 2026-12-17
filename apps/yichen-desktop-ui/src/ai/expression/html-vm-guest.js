// This bundle is evaluated inside a fresh QuickJS realm, never in the browser.
// The surface owns its own allowlist; these values only bound the virtual document.
import "./html-vm-guest-builtins.js";
import {
  CustomEvent, DOMParser, Document, Element, Event, EventTarget, HTMLClasses,
  InputEvent, Node, NodeFilter, SVGElement,
} from "linkedom/worker";

const realm = globalThis;
const parse = JSON.parse;
const encode = JSON.stringify;
const evaluate = (0, eval);
const compile = Function;
const now = Date.now.bind(Date);
const MAX_HTML = 128 * 1024;
const MAX_NODES = 1200;
const MAX_CONTENT = 192 * 1024;
const MAX_STYLES = 24 * 1024;
const MAX_DRAW_COMMANDS = 8192;
const budgetExceeded = new RangeError("HTML guest budget exceeded");
const limit = () => { throw budgetExceeded; };
const invalid = () => { throw new TypeError("Invalid HTML guest operation"); };
const tag = (node) => node?.nodeType === 1 ? node.localName.toLowerCase() : "";
const getAttr = (node, name) => node.getAttributeNode(name)?.value ?? null;
const HEAD_CONTENT = new Set(["base", "link", "meta", "noscript", "script", "style", "template", "title"]);
const OMIT = new Set([...HEAD_CONTENT, "embed", "frame", "frameset", "iframe", "object", "param", "portal"]);
const CLASSIC_SCRIPT = new Set([
  "", "application/ecmascript", "application/javascript", "application/x-ecmascript",
  "application/x-javascript", "text/ecmascript", "text/javascript", "text/javascript1.0",
  "text/javascript1.1", "text/javascript1.2", "text/javascript1.3", "text/javascript1.4",
  "text/javascript1.5", "text/jscript", "text/livescript", "text/x-ecmascript", "text/x-javascript",
]);

let document;
let scripts = [];
let scriptIndex = 0;
let currentScript = null;
let readyState = "loading";
let focused = null;
const ids = new WeakMap();
let visible = new Map();
let nextId = 1;
let dirty = true;

function createDocument(html) {
  const parsed = new DOMParser().parseFromString(html, "text/html");
  const top = [...parsed.childNodes].filter((node) => node.nodeType !== 10);
  const root = top.find((node) => tag(node) === "html") ?? parsed.createElement("html");
  const nodes = top.flatMap((node) => node === root ? [...node.childNodes] : [node]);
  const head = nodes.find((node) => tag(node) === "head") ?? parsed.createElement("head");
  const body = nodes.find((node) => tag(node) === "body") ?? parsed.createElement("body");
  const headContent = [];
  const bodyContent = [];
  let inBody = false;
  for (const node of nodes) {
    const name = tag(node);
    if (name === "head") headContent.push(...node.childNodes);
    else if (name === "body") {
      inBody = true;
      bodyContent.push(...node.childNodes);
    } else if (!inBody && (HEAD_CONTENT.has(name) || node.nodeType === 8 ||
               (node.nodeType === 3 && !node.data.trim()))) {
      headContent.push(node);
    } else {
      inBody = true;
      bodyContent.push(node);
    }
  }
  // Append in parser order without spreading an untrusted number of arguments.
  for (const node of top) if (node !== root) node.remove();
  root.replaceChildren(head, body);
  head.replaceChildren();
  body.replaceChildren();
  for (const node of headContent) head.appendChild(node);
  for (const node of bodyContent) body.appendChild(node);
  if (!root.parentNode) parsed.appendChild(root);
  return parsed;
}

const inbound = new Set([
  "click", "dblclick", "focusin", "focusout", "input", "change", "keydown", "keyup",
  "mousedown", "mousemove", "mouseup", "pointerdown", "pointermove", "pointerup", "pointercancel",
]);
const handlers = new WeakMap();
const eventListeners = new WeakMap();
const dispatching = new WeakSet();
const inlineHandlers = new WeakMap();

function optionsCapture(options) {
  return typeof options === "boolean" ? options : Boolean(options?.capture);
}

function addListener(type, callback, options) {
  if (!callback) return;
  type = String(type);
  const capture = optionsCapture(options);
  const events = eventListeners.get(this) ?? new Map();
  eventListeners.set(this, events);
  const entries = events.get(type) ?? [];
  if (!entries.some((entry) => entry.callback === callback && entry.capture === capture)) {
    entries.push({ callback, capture, once: Boolean(options?.once) });
    events.set(type, entries);
  }
}

function removeListener(type, callback, options) {
  const entries = eventListeners.get(this)?.get(String(type));
  const capture = optionsCapture(options);
  const index = entries?.findIndex((entry) => entry.callback === callback && entry.capture === capture) ?? -1;
  if (index >= 0) entries.splice(index, 1);
}

function getHandler(target, type) {
  const assigned = handlers.get(target);
  if (assigned?.has(type)) return assigned.get(type);
  const source = target.nodeType === 1 ? getAttr(target, "on" + type) : null;
  if (source === null) return null;
  const cached = inlineHandlers.get(target) ?? new Map();
  inlineHandlers.set(target, cached);
  if (cached.get(type)?.source !== source) cached.set(type, { source, callback: compile("event", source) });
  return cached.get(type).callback;
}

function defineHandlers(target) {
  for (const type of [...inbound, "blur", "focus", "load", "error", "readystatechange", "reset", "submit", "toggle"]) {
    Object.defineProperty(target, "on" + type, {
      configurable: true,
      get() { return getHandler(this, type); },
      set(callback) {
        const assigned = handlers.get(this) ?? new Map();
        handlers.set(this, assigned);
        assigned.set(type, typeof callback === "function" ? callback : null);
      },
    });
  }
}

function dispatch(event) {
  if (!event?.type || dispatching.has(event)) return invalid();
  const path = [this];
  for (let node = this; node !== realm;) {
    node = node === document ? realm : node.parentNode;
    if (!node) break;
    path.push(node);
    if (path.length > 256) return limit();
  }
  const invoke = (node, phase, capture) => {
    event.currentTarget = node;
    event.eventPhase = phase;
    const entries = eventListeners.get(node)?.get(event.type);
    const parserHandler = !capture && node.nodeType === 1 && getAttr(node, "on" + event.type) !== null;
    const runHandler = () => {
      if (getHandler(node, event.type)?.call(node, event) === false) event.preventDefault();
    };
    if (parserHandler) runHandler();
    if (entries) {
      for (const entry of entries.slice()) {
        if (event._stopImmediatePropagationFlag) break;
        if (entry.capture !== capture || !entries.includes(entry)) continue;
        if (entry.once) removeListener.call(node, event.type, entry.callback, capture);
        if (typeof entry.callback === "function") entry.callback.call(node, event);
        else entry.callback.handleEvent?.(event);
      }
    }
    if (!capture && !parserHandler && !event._stopImmediatePropagationFlag) runHandler();
  };
  dispatching.add(event);
  event.target = this;
  event.srcElement = this;
  event._path = path.map((currentTarget) => ({ currentTarget, target: this }));
  try {
    for (let i = path.length - 1; i > 0 && !event.cancelBubble; --i) invoke(path[i], 1, true);
    if (!event.cancelBubble) {
      invoke(this, 2, true);
      if (!event._stopImmediatePropagationFlag) invoke(this, 2, false);
    }
    for (let i = 1; event.bubbles && !event.cancelBubble && i < path.length; ++i) invoke(path[i], 3, false);
    return !event.defaultPrevented && event.returnValue !== false;
  } finally {
    dispatching.delete(event);
    event.currentTarget = null;
    event._path = [];
    event.eventPhase = 0;
    event.cancelBubble = false;
    event._stopImmediatePropagationFlag = false;
  }
}

const preventDefault = Event.prototype.preventDefault;
Event.prototype.preventDefault = function () { if (this.cancelable) preventDefault.call(this); };
Object.assign(EventTarget.prototype, {
  addEventListener: addListener, removeEventListener: removeListener, dispatchEvent: dispatch,
});
defineHandlers(HTMLClasses.HTMLElement.prototype);
defineHandlers(SVGElement.prototype);
defineHandlers(Document.prototype);
defineHandlers(realm);

class MouseEvent extends Event {
  constructor(type, init = {}) {
    super(type, init);
    this.offsetX = this.clientX = this.pageX = this.x = Number(init.offsetX ?? init.clientX ?? 0);
    this.offsetY = this.clientY = this.pageY = this.y = Number(init.offsetY ?? init.clientY ?? 0);
    this.button = Number(init.button ?? 0);
    this.buttons = Number(init.buttons ?? 0);
  }
}
class PointerEvent extends MouseEvent {
  constructor(type, init = {}) {
    super(type, init);
    this.pointerType = init.pointerType ?? "mouse";
    this.pointerId = init.pointerId ?? 1;
    this.isPrimary = init.isPrimary ?? true;
  }
}
class KeyboardEvent extends Event {
  constructor(type, init = {}) {
    super(type, init);
    this.key = String(init.key ?? "");
    this.code = String(init.code ?? (
      /^[a-z]$/i.test(this.key) ? "Key" + this.key.toUpperCase() :
        /^[0-9]$/.test(this.key) ? "Digit" + this.key : this.key === " " ? "Space" : this.key
    ));
  }
}

const formValues = new WeakMap();
const formChecks = new WeakMap();
const selections = new WeakMap();
const prototype = (name) => HTMLClasses[name].prototype;
const descriptor = (get, set) => ({ configurable: true, get, set });
const property = (name) => descriptor(function () { return getAttr(this, name) ?? ""; },
  function (value) { this.setAttribute(name, value); });
const flag = (name) => descriptor(function () { return this.hasAttribute(name); },
  function (value) { this.toggleAttribute(name, Boolean(value)); });
const inputType = (node) => (getAttr(node, "type") || "text").toLowerCase();
const checkable = (node) => tag(node) === "input" && ["checkbox", "radio"].includes(inputType(node));
const controls = (form) => [...form.ownerDocument.querySelectorAll("button, input, select, textarea")]
  .filter((control) => ownerForm(control) === form);

function inputValue(node) {
  const raw = formValues.get(node) ?? getAttr(node, "value");
  if (inputType(node) !== "range") return raw ?? (checkable(node) ? "on" : "");
  const number = (value, fallback) => value?.trim() && Number.isFinite(Number(value)) ? Number(value) : fallback;
  const low = number(getAttr(node, "min"), 0);
  const high = Math.max(low, number(getAttr(node, "max"), 100));
  return String(Math.max(low, Math.min(high, number(raw, low / 2 + high / 2))));
}

function ownerForm(node) {
  const id = getAttr(node, "form");
  const form = id === null ? node.closest("form") : node.ownerDocument.getElementById(id);
  return tag(form) === "form" ? form : null;
}

function setChecked(node, checked) {
  formChecks.set(node, Boolean(checked));
  const name = getAttr(node, "name");
  if (checked && inputType(node) === "radio" && name) {
    const form = ownerForm(node);
    for (const other of node.ownerDocument.getElementsByTagName("input")) {
      if (other !== node && inputType(other) === "radio" && getAttr(other, "name") === name &&
          ownerForm(other) === form) formChecks.set(other, false);
    }
  }
}

function selected(select) {
  const options = select.options;
  if (selections.has(select)) {
    const option = selections.get(select);
    if (option === null || options.includes(option)) return option;
  }
  return options.findLast((option) => option.hasAttribute("selected")) ?? options[0] ?? null;
}

Object.defineProperties(prototype("HTMLInputElement"), {
  value: descriptor(function () { return inputValue(this); },
    function (value) { formValues.set(this, String(value ?? "")); }),
  type: descriptor(function () { return inputType(this); }, function (value) { this.setAttribute("type", value); }),
  valueAsNumber: descriptor(function () { return this.value.trim() ? Number(this.value) : NaN; },
    function (value) { this.value = Number.isFinite(value) ? String(value) : ""; }),
  checked: descriptor(function () { return formChecks.get(this) ?? this.hasAttribute("checked"); },
    function (value) { setChecked(this, value); }),
  defaultValue: property("value"),
  defaultChecked: flag("checked"),
});
Object.defineProperties(prototype("HTMLTextAreaElement"), {
  value: descriptor(function () { return formValues.get(this) ?? this.textContent; },
    function (value) { formValues.set(this, String(value ?? "")); }),
  defaultValue: descriptor(function () { return this.textContent; }, function (value) { this.textContent = value; }),
});
Object.defineProperties(prototype("HTMLSelectElement"), {
  value: descriptor(function () { return selected(this)?.value ?? ""; },
    function (value) { selections.set(this, this.options.find((option) => option.value === String(value)) ?? null); }),
  selectedIndex: descriptor(function () { return this.options.indexOf(selected(this)); },
    function (index) { selections.set(this, this.options[Number(index)] ?? null); }),
  selectedOptions: descriptor(function () { const option = selected(this); return option ? [option] : []; }),
});
Object.defineProperties(prototype("HTMLOptionElement"), {
  value: descriptor(function () { return getAttr(this, "value") ?? this.textContent.trim(); },
    function (value) { this.setAttribute("value", value); }),
  selected: descriptor(function () {
    const select = this.closest("select");
    return select ? selected(select) === this : this.hasAttribute("selected");
  }, function (value) {
    const select = this.closest("select");
    if (!select) this.toggleAttribute("selected", Boolean(value));
    else if (value || selected(select) === this) selections.set(select, value ? this : null);
  }),
  defaultSelected: flag("selected"),
});
Object.defineProperty(prototype("HTMLDetailsElement"), "open", flag("open"));
for (const name of ["HTMLButtonElement", "HTMLInputElement", "HTMLSelectElement", "HTMLTextAreaElement"]) {
  Object.defineProperty(prototype(name), "form", descriptor(function () { return ownerForm(this); }));
}
Object.defineProperty(prototype("HTMLButtonElement"), "value", property("value"));

function submit(form, submitter = null) {
  const event = new Event("submit", { bubbles: true, cancelable: true });
  event.submitter = submitter;
  form.dispatchEvent(event); // Submission never navigates outside the guest.
}
function reset(form) {
  if (form.dispatchEvent(new Event("reset", { bubbles: true, cancelable: true }))) {
    for (const control of controls(form)) {
      formValues.delete(control);
      formChecks.delete(control);
      selections.delete(control);
    }
  }
}
Object.defineProperties(prototype("HTMLFormElement"), {
  elements: descriptor(function () { return controls(this); }),
  requestSubmit: { configurable: true, value(button) { submit(this, button); } },
  submit: { configurable: true, value() {} },
  reset: { configurable: true, value() { reset(this); } },
});

class FormData {
  #entries = [];
  constructor(form, submitter) {
    if (form === undefined) return;
    if (tag(form) !== "form") return invalid();
    for (const field of controls(form)) {
      const name = getAttr(field, "name");
      const type = inputType(field);
      if (name === null || name === "" || field.disabled ||
          (["submit", "button", "image", "reset", "file"].includes(type) && field !== submitter) ||
          (tag(field) === "button" && field !== submitter) || (checkable(field) && !field.checked)) continue;
      this.append(name, field.value);
    }
  }
  append(name, value) { this.#entries.push([String(name), String(value)]); }
  delete(name) { this.#entries = this.#entries.filter(([key]) => key !== String(name)); }
  get(name) { return this.#entries.find(([key]) => key === String(name))?.[1] ?? null; }
  getAll(name) { return this.#entries.filter(([key]) => key === String(name)).map((entry) => entry[1]); }
  has(name) { return this.#entries.some(([key]) => key === String(name)); }
  set(name, value) {
    const first = this.#entries.findIndex(([key]) => key === String(name));
    this.delete(name);
    this.#entries.splice(first < 0 ? this.#entries.length : first, 0, [String(name), String(value)]);
  }
  *entries() { for (const entry of this.#entries) yield entry.slice(); }
  *keys() { for (const [key] of this.#entries) yield key; }
  *values() { for (const [, value] of this.#entries) yield value; }
  forEach(callback, thisArg) { for (const [key, value] of this) callback.call(thisArg, value, key, this); }
  [Symbol.iterator]() { return this.entries(); }
}

function actionType(button) {
  const type = getAttr(button, "type")?.toLowerCase();
  return tag(button) === "button" && type !== "reset" && type !== "button" ? "submit" : type;
}

function click(node, event, checked) {
  const action = node.closest("button, input, summary");
  if (action?.disabled) return;
  let previous;
  if (action && checkable(action)) {
    const form = ownerForm(action);
    const group = inputType(action) === "radio" && getAttr(action, "name") ?
      [...action.ownerDocument.getElementsByTagName("input")].filter((field) =>
        inputType(field) === "radio" && getAttr(field, "name") === getAttr(action, "name") && ownerForm(field) === form) : [action];
    previous = group.map((field) => [field, field.checked]);
    setChecked(action, checked ?? (inputType(action) === "radio" || !action.checked));
  }
  if (!node.dispatchEvent(event)) {
    for (const [field, value] of previous ?? []) formChecks.set(field, value);
    return;
  }
  if (!action) return;
  if (checked === undefined && previous?.some(([field, value]) => field.checked !== value)) {
    action.dispatchEvent(new Event("input", { bubbles: true }));
    action.dispatchEvent(new Event("change", { bubbles: true }));
  }
  if (tag(action) === "summary" && tag(action.parentElement) === "details") {
    action.parentElement.open = !action.parentElement.open;
    action.parentElement.dispatchEvent(new Event("toggle"));
  }
  const form = ownerForm(action);
  if (form && actionType(action) === "submit") submit(form, action);
  else if (form && actionType(action) === "reset") reset(form);
}

function focus(node) {
  if (focused === node) return;
  blur(focused);
  focused = node;
  node.dispatchEvent(new Event("focus"));
  node.dispatchEvent(new Event("focusin", { bubbles: true }));
}
function blur(node) {
  if (!node || node !== focused) return;
  focused = null;
  node.dispatchEvent(new Event("blur"));
  node.dispatchEvent(new Event("focusout", { bubbles: true }));
}
Object.assign(prototype("HTMLElement"), {
  click() { click(this, new MouseEvent("click", { bubbles: true, cancelable: true })); },
  focus() { focus(this); },
  blur() { blur(this); },
});

const epoch = now();
let clock = epoch;
let nextTimer = 1;
const timers = new Map();
const animations = new Map();
function schedule(callback, delay, repeats, args) {
  if (timers.size + animations.size >= 256) return limit();
  const duration = Math.min(2147483647, Math.max(repeats ? 1 : 0, Number(delay) || 0));
  if (typeof callback !== "function") {
    const source = String(callback);
    callback = () => evaluate(source);
  }
  const id = nextTimer++;
  timers.set(id, { callback, args, at: clock + duration, duration, repeats });
  return id;
}
function animation(callback) {
  if (typeof callback !== "function") return invalid();
  if (timers.size + animations.size >= 256) return limit();
  const id = nextTimer++;
  animations.set(id, callback);
  return id;
}
function tick(input) {
  const timestamp = input ? parse(input).now : now();
  if (Number.isFinite(timestamp)) clock = Math.max(clock, timestamp);
  const scheduledFrames = [...animations.keys()];
  const due = [...timers].filter(([, entry]) => entry.at <= clock).sort((a, b) => a[1].at - b[1].at);
  for (const [id, entry] of due.slice(0, 64)) {
    if (!timers.has(id)) continue;
    dirty = true;
    if (entry.repeats) entry.at = clock + entry.duration;
    else timers.delete(id);
    Reflect.apply(entry.callback, realm, entry.args);
  }
  for (const id of scheduledFrames.slice(0, 64)) {
    const callback = animations.get(id);
    if (!callback) continue;
    dirty = true;
    animations.delete(id);
    Reflect.apply(callback, realm, [clock - epoch]);
  }
  return "";
}

const canvasStates = new WeakMap();
const contextCanvases = new WeakMap();
const matrixIdentity = [1, 0, 0, 1, 0, 0];
const canvasDefaults = {
  fillStyle: "#000000", strokeStyle: "#000000", lineWidth: 1, lineCap: "butt", lineJoin: "miter",
  miterLimit: 10, lineDashOffset: 0, globalAlpha: 1, globalCompositeOperation: "source-over",
  font: "10px sans-serif", textAlign: "start", textBaseline: "alphabetic", direction: "inherit",
  shadowColor: "rgba(0, 0, 0, 0)", shadowBlur: 0, shadowOffsetX: 0, shadowOffsetY: 0,
};
const canvasDimension = (raw, fallback, max) => {
  if (raw === null || raw === "" || !Number.isFinite(Number(raw))) return fallback;
  return Math.min(max, Math.max(1, Math.trunc(Number(raw))));
};
const canvasWidth = (node) => canvasDimension(getAttr(node, "width"), 300, 1024);
const canvasHeight = (node) => canvasDimension(getAttr(node, "height"), 150, 768);
const freshPaint = () => ({ props: {}, matrix: matrixIdentity, clipped: false, dash: [] });
const finite = (number) => Number.isFinite(number) && Math.abs(number) <= 32768;
const matrixEquals = (a, b) => a.every((item, index) => item === b[index]);

function paintState(canvas) {
  const width = canvasWidth(canvas);
  const height = canvasHeight(canvas);
  let state = canvasStates.get(canvas);
  if (!state) {
    const context = Object.create(CanvasRenderingContext2D.prototype);
    contextCanvases.set(context, canvas);
    state = { context };
    canvasStates.set(canvas, state);
  }
  if (state.width !== width || state.height !== height) {
    Object.assign(state, { width, height, paint: freshPaint(), history: [], path: [], stack: [] });
  }
  return state;
}

function command(state, name, ...args) {
  if (state.history.length >= MAX_DRAW_COMMANDS) return limit();
  const item = [name, ...args];
  state.history.push(item);
  return item;
}

function multiply(a, b) {
  return [
    a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1],
    a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3],
    a[0] * b[4] + a[2] * b[5] + a[4], a[1] * b[4] + a[3] * b[5] + a[5],
  ];
}

function compactClear(state, [x, y, w, h]) {
  const { matrix: m, clipped, props, dash } = state.paint;
  if (clipped || state.stack.length || m[1] !== 0 || m[2] !== 0 ||
      !m.every(finite) || state.path.some(([matrix]) => !matrix.every(finite))) return false;
  const left = x * m[0] + m[4];
  const right = left + w * m[0];
  const top = y * m[3] + m[5];
  const bottom = top + h * m[3];
  if (Math.min(left, right) > 0 || Math.max(left, right) < state.width ||
      Math.min(top, bottom) > 0 || Math.max(top, bottom) < state.height) return false;
  // Replay from a blank canvas, but keep the live context's path and drawing state.
  state.history = [];
  for (const [name, value] of Object.entries(props)) command(state, "set", name, value);
  if (dash.length) command(state, "setLineDash", ...dash);
  let transform = matrixIdentity;
  for (const [matrix, item] of state.path) {
    if (!matrixEquals(matrix, transform)) command(state, "setTransform", ...matrix);
    command(state, ...item);
    transform = matrix;
  }
  if (!matrixEquals(m, transform)) command(state, "setTransform", ...m);
  return true;
}

class CanvasRenderingContext2D {
  get canvas() { return contextCanvases.get(this); }
  reset() {
    const state = paintState(this.canvas);
    state.width = undefined;
    paintState(this.canvas);
  }
  save() {
    const state = paintState(this.canvas);
    if (state.stack.length >= 32) return limit();
    const paint = state.paint;
    state.stack.push({ ...paint, props: { ...paint.props } });
    command(state, "save");
  }
  restore() {
    const state = paintState(this.canvas);
    if (!state.stack.length) return;
    state.paint = state.stack.pop();
    command(state, "restore");
  }
  setLineDash(input) {
    const args = [...input].map(Number);
    if (args.length > 16 || !args.every((value) => finite(value) && value >= 0)) return;
    const state = paintState(this.canvas);
    state.paint.dash = args;
    command(state, "setLineDash", ...args);
  }
  getLineDash() {
    const { dash } = paintState(this.canvas).paint;
    return dash.length % 2 ? [...dash, ...dash] : dash.slice();
  }
  getTransform() {
    const [a, b, c, d, e, f] = paintState(this.canvas).paint.matrix;
    return { a, b, c, d, e, f, is2D: true, isIdentity: matrixEquals([a, b, c, d, e, f], matrixIdentity) };
  }
  setTransform(...args) {
    if (args.length === 1 && args[0] && typeof args[0] === "object") {
      const { a = 1, b = 0, c = 0, d = 1, e = 0, f = 0 } = args[0];
      args = [a, b, c, d, e, f];
    }
    if (args.length !== 6 || !args.every(finite)) return;
    const state = paintState(this.canvas);
    state.paint.matrix = args;
    command(state, "setTransform", ...args);
  }
  resetTransform() {
    const state = paintState(this.canvas);
    state.paint.matrix = matrixIdentity;
    command(state, "resetTransform");
  }
  transform(...args) {
    if (args.length === 6 && args.every(finite)) this.setTransform(multiply(paintState(this.canvas).paint.matrix, args));
  }
}
for (const [name, fallback] of Object.entries(canvasDefaults)) {
  Object.defineProperty(CanvasRenderingContext2D.prototype, name, descriptor(
    function () { return paintState(this.canvas).paint.props[name] ?? fallback; },
    function (value) {
      if (typeof fallback === "number" ? !finite(value) : typeof value !== "string" || value.length > 256) return;
      if ((name === "lineWidth" || name === "miterLimit") && value <= 0 ||
          name === "shadowBlur" && value < 0 || name === "globalAlpha" && (value < 0 || value > 1)) return;
      const state = paintState(this.canvas);
      if ((state.paint.props[name] ?? fallback) === value) return;
      state.paint.props[name] = value;
      command(state, "set", name, value);
    },
  ));
}
const pathCommand = new Set(["moveTo", "lineTo", "rect", "arc", "arcTo", "ellipse",
  "quadraticCurveTo", "bezierCurveTo", "closePath", "roundRect"]);
const methodArguments = {
  fillRect: [4], strokeRect: [4], clearRect: [4], beginPath: [0], closePath: [0], moveTo: [2],
  lineTo: [2], rect: [4], arc: [5, 6], arcTo: [5], ellipse: [7, 8], quadraticCurveTo: [4],
  bezierCurveTo: [6], roundRect: [4, 5], fill: [0, 1], stroke: [0], clip: [0, 1],
  fillText: [3, 4], strokeText: [3, 4], translate: [2], rotate: [1], scale: [2],
};
for (const [name, lengths] of Object.entries(methodArguments)) {
  CanvasRenderingContext2D.prototype[name] = function (...args) {
    if (!lengths.includes(args.length)) return;
    const fillRule = name === "fill" || name === "clip";
    const text = name === "fillText" || name === "strokeText";
    const direction = name === "arc" && args.length === 6 || name === "ellipse" && args.length === 8;
    if (fillRule && args.length && args[0] !== "nonzero" && args[0] !== "evenodd") return;
    if (text) {
      args[0] = String(args[0]);
      if (args[0].length > 512) return limit();
    }
    if (direction) args[args.length - 1] = Boolean(args.at(-1));
    if (!fillRule && !args.slice(text ? 1 : 0, direction ? -1 : undefined).every(finite)) return;
    if ((name === "arc" && args[2] < 0) || (name === "ellipse" && (args[2] < 0 || args[3] < 0)) ||
        (name === "arcTo" && args[4] < 0) || (name === "roundRect" && args[4] < 0)) return;
    const state = paintState(this.canvas);
    if (pathCommand.has(name) && state.path.length >= 1024) return limit();
    if (name === "clearRect" && compactClear(state, args)) return;
    if (name === "beginPath") state.path = [];
    if (name === "clip") state.paint.clipped = true;
    if (name === "translate") state.paint.matrix = multiply(state.paint.matrix, [1, 0, 0, 1, args[0], args[1]]);
    if (name === "scale") state.paint.matrix = multiply(state.paint.matrix, [args[0], 0, 0, args[1], 0, 0]);
    if (name === "rotate") {
      const sin = Math.sin(args[0]);
      const cos = Math.cos(args[0]);
      state.paint.matrix = multiply(state.paint.matrix, [cos, sin, -sin, cos, 0, 0]);
    }
    const item = command(state, name, ...args);
    if (pathCommand.has(name)) state.path.push([state.paint.matrix, item]);
  };
}

Object.defineProperties(prototype("HTMLCanvasElement"), {
  width: descriptor(function () { return canvasWidth(this); }, function (value) {
    this.setAttribute("width", value);
    canvasStates.get(this)?.context.reset();
  }),
  height: descriptor(function () { return canvasHeight(this); }, function (value) {
    this.setAttribute("height", value);
    canvasStates.get(this)?.context.reset();
  }),
  // Pointer coordinates are already mapped to this virtual pixel box by the surface.
  clientWidth: descriptor(function () { return canvasWidth(this); }),
  clientHeight: descriptor(function () { return canvasHeight(this); }),
  getBoundingClientRect: {
    configurable: true,
    value() {
      const width = canvasWidth(this);
      const height = canvasHeight(this);
      return { x: 0, y: 0, top: 0, left: 0, width, height, right: width, bottom: height };
    },
  },
  getContext: { configurable: true, value(kind) { return kind === "2d" ? paintState(this).context : null; } },
});

function renderFrame() {
  let count = 0;
  let content = 0;
  let commands = 0;
  let area = 0;
  let styleLength = 0;
  const active = new Map();
  const styles = [];
  function charge(value) {
    content += value.length;
    if (content > MAX_CONTENT) return limit();
    return value;
  }
  function tree(node, depth) {
    if (depth > 32 || ++count > MAX_NODES) return limit();
    if (node.nodeType === 3) return charge(node.data);
    const name = tag(node);
    if (!name || OMIT.has(name)) return null;
    if (!/^[a-z][a-z0-9-]{0,63}$/.test(name)) return null;
    let id = ids.get(node);
    if (!id) ids.set(node, id = nextId++);
    active.set(id, node);
    const attrs = Object.create(null);
    let attrCount = 0;
    for (const attribute of node.attributes) {
      const key = attribute.name.toLowerCase();
      if (!/^[a-z_:][a-z0-9_:.-]{0,63}$/.test(key) || key.startsWith("on") ||
          key === "__proto__" || key === "prototype" || key === "constructor") continue;
      if (++attrCount > 32 || attribute.value.length > 4096) return limit();
      attrs[charge(key)] = charge(attribute.value);
    }
    const children = [];
    for (const child of node.childNodes) {
      const rendered = tree(child, depth + 1);
      if (rendered !== null) children.push(rendered);
    }
    const result = { id, tag: name, attrs, children };
    if (name === "input" || name === "textarea" || name === "select") {
      if (String(node.value).length > 4096) return limit();
      result.value = charge(String(node.value));
    }
    if (checkable(node)) result.checked = Boolean(node.checked);
    if (name === "canvas") {
      const width = canvasWidth(node);
      const height = canvasHeight(node);
      area += width * height;
      if (area > 1_572_864) return limit();
      attrs.width = String(width);
      attrs.height = String(height);
      if (Object.keys(attrs).length > 32) return limit();
      const state = canvasStates.get(node);
      if (state) {
        const history = paintState(node).history;
        commands += history.length;
        if (commands > MAX_DRAW_COMMANDS) return limit();
        result.canvas = history;
      }
    }
    return result;
  }
  for (const sheet of document.getElementsByTagName("style")) {
    if (sheet.closest("template, iframe, object, noscript")) continue;
    const css = sheet.textContent;
    styleLength += css.length;
    if (styles.length >= 16 || styleLength > MAX_STYLES) return limit();
    styles.push(charge(css));
  }
  const root = tree(document.body, 0);
  if (!root || root.tag !== "body") return invalid();
  const frame = encode({ root, styles });
  if (frame.length > 240 * 1024) return limit();
  visible = active;
  return frame;
}

function snapshot() {
  if (!dirty) return "";
  try {
    const frame = renderFrame();
    dirty = false;
    return frame;
  } catch (error) {
    if (error === budgetExceeded) return "!";
    throw error;
  }
}

function event(input) {
  const data = parse(input);
  const node = visible.get(data.id);
  if (!inbound.has(data.type) || !node?.isConnected) return "";
  dirty = true;
  const { type } = data;
  const init = { bubbles: true, cancelable: true };
  if (type === "focusin") focus(node);
  else if (type === "focusout") blur(node);
  else if (type === "input" || type === "change") {
    if (checkable(node) && typeof data.checked === "boolean") node.checked = data.checked;
    else if (["input", "textarea", "select"].includes(tag(node)) && typeof data.value === "string" &&
             data.value.length <= 4096) node.value = data.value;
    node.dispatchEvent(type === "input" ? new InputEvent(type, init) : new Event(type, init));
  } else if (type === "keydown" || type === "keyup") {
    const key = typeof data.key === "string" ? data.key.slice(0, 64) : "";
    const accepted = node.dispatchEvent(new KeyboardEvent(type, { ...init, key }));
    if (accepted && type === "keydown" && key === "Enter" && tag(node) === "input" &&
        ["text", "number", "search", "email", "url", "tel", "password"].includes(inputType(node))) {
      const form = ownerForm(node);
      if (form) {
        const trigger = controls(form).find((field) => ["button", "input"].includes(tag(field)) &&
          !field.disabled && actionType(field) === "submit");
        if (trigger) trigger.click();
        else submit(form);
      }
    }
  } else {
    const Mouse = type.startsWith("pointer") ? PointerEvent : MouseEvent;
    const pointer = new Mouse(type, { ...init, offsetX: finite(data.x) ? data.x : 0,
      offsetY: finite(data.y) ? data.y : 0, buttons: finite(data.buttons) ? data.buttons : 0 });
    if (type === "click") click(node, pointer, typeof data.checked === "boolean" ? data.checked : undefined);
    else node.dispatchEvent(pointer);
  }
  return "";
}

function start(input) {
  const html = parse(input).html;
  if (document || typeof html !== "string" || html.length > MAX_HTML) return invalid();
  document = createDocument(html);
  const view = document.defaultView;
  Object.assign(realm, HTMLClasses, {
    document, window: realm, self: realm, top: realm, parent: realm, Node, Element, Document, SVGElement, NodeFilter,
    DOMParser, Event, EventTarget, CustomEvent, MouseEvent, PointerEvent, KeyboardEvent, InputEvent, FormData,
    Image: view.Image, MutationObserver: view.MutationObserver, customElements: view.customElements,
    CanvasRenderingContext2D, devicePixelRatio: 1, performance: { now: () => clock - epoch, timeOrigin: epoch },
    addEventListener: addListener.bind(realm), removeEventListener: removeListener.bind(realm),
    dispatchEvent: dispatch.bind(realm),
    setTimeout: (callback, delay, ...args) => schedule(callback, delay, false, args),
    setInterval: (callback, delay, ...args) => schedule(callback, delay, true, args),
    clearTimeout: (id) => { timers.delete(Number(id)); },
    clearInterval: (id) => { timers.delete(Number(id)); },
    requestAnimationFrame: animation, cancelAnimationFrame: (id) => { animations.delete(Number(id)); },
    queueMicrotask: (callback) => {
      if (typeof callback !== "function") return invalid();
      Promise.resolve().then(callback);
    },
  });
  Object.defineProperties(document, {
    defaultView: descriptor(() => realm),
    readyState: descriptor(() => readyState),
    activeElement: descriptor(() => focused?.isConnected ? focused : document.body),
    currentScript: descriptor(() => currentScript),
  });
  const named = document.querySelectorAll("[id]");
  if (named.length > MAX_NODES) return limit();
  for (const element of named) {
    const id = element.id;
    if (id.length > 64 || !/^[A-Za-z_$][\w$]*$/.test(id) || id in realm) continue;
    Object.defineProperty(realm, id, descriptor(() => document.getElementById(id) ?? undefined, (value) => {
      Object.defineProperty(realm, id, { configurable: true, enumerable: true, writable: true, value });
    }));
  }
  const modules = [];
  for (const node of document.getElementsByTagName("script")) {
    if (node.hasAttribute("src") || node.closest("template, iframe, object, noscript")) continue;
    const type = (getAttr(node, "type") ?? "").trim().toLowerCase();
    const module = type === "module";
    if (!module && (!CLASSIC_SCRIPT.has(type.split(";")[0].trim()) || node.hasAttribute("nomodule"))) continue;
    if (scripts.length + modules.length >= 32) return limit();
    (module ? modules : scripts).push({ node, module });
  }
  scripts.push(...modules);
  return "";
}

function nextScript() {
  currentScript = null;
  const item = scripts[scriptIndex++];
  if (!item) return "";
  if (item.module) interactive();
  else currentScript = item.node;
  return encode({ source: item.node.textContent, module: item.module });
}

function interactive() {
  if (readyState !== "loading") return;
  readyState = "interactive";
  document.dispatchEvent(new Event("readystatechange"));
}
function finish() {
  currentScript = null;
  scripts = [];
  interactive();
  document.dispatchEvent(new Event("DOMContentLoaded", { bubbles: true }));
  readyState = "complete";
  document.dispatchEvent(new Event("readystatechange"));
  const event = new Event("load");
  dispatch.call(realm, event);
  document.body.onload?.call(realm, event);
  return "";
}

realm.__yichenHtmlVm = { start, nextScript, finish, event, tick, snapshot };
