let path = "{{PATH}}";
const embedded = {{EMBEDDED}},
  app = document.querySelector("#app");
let assistantName = {{ASSISTANT_NAME_JSON}},
  assistantAvatarAttr = {{ASSISTANT_AVATAR_ATTR_JSON}};
const fragmentToken =
  new URLSearchParams(location.hash.slice(1)).get("access_token") || "";
if (fragmentToken) sessionStorage.setItem("yichen_access_token", fragmentToken);
const accessToken =
  fragmentToken || sessionStorage.getItem("yichen_access_token") || "";
const byId = (id) => document.getElementById(id);
let settingsViewSequence = 0;
const settingsReadFlights = new Map();
const settingsReadFamilies = {
  "/api/llm/channels": "model",
  "/api/napcat/settings": "qq",
  "/api/onebot/settings": "qq",
};
function settingsReadFamily(view) {
  if (/^model-(home|chat|vision|stt|tts|embedding|rerank)$/.test(view)) return "model";
  if (view.startsWith("qq-")) return "qq";
  return null;
}
function discardSettingsReadFlights(keepFamily = null) {
  for (const [url, flight] of settingsReadFlights) {
    if (settingsReadFamilies[url] === keepFamily) continue;
    settingsReadFlights.delete(url);
    flight.controller.abort();
  }
}
function createSettingsView() {
  return {
    sequence: ++settingsViewSequence,
    active: true,
    cleanups: new Set(),
    guards: new Set(),
    hostLeaveGuards: new Set(),
    mutations: 0,
    reader: typeof AbortController === "function" ? new AbortController() : null,
  };
}
let settingsView = createSettingsView();
function captureSettingsView() {
  const view = settingsView;
  const register = (collection, callback) => {
    if (typeof callback !== "function") return () => {};
    if (!view.active) {
      if (collection === view.cleanups) callback();
      return () => {};
    }
    collection.add(callback);
    return () => collection.delete(callback);
  };
  return {
    isCurrent: () => view.active && settingsView === view,
    onCleanup: callback => register(view.cleanups, callback),
    onBeforeLeave: callback => register(view.guards, callback),
    onBeforeHostLeave: callback => register(view.hostLeaveGuards, callback),
  };
}
function registerSettingsPageCleanup(callback) {
  return captureSettingsView().onCleanup(callback);
}
function registerSettingsNavigationGuard(callback) {
  return captureSettingsView().onBeforeLeave(callback);
}
function registerSettingsHostLeaveGuard(callback) {
  return captureSettingsView().onBeforeHostLeave(callback);
}
function inspectSettingsNavigation(forHost = false) {
  if (settingsView.mutations > 0)
    return { block: { kind: "block", message: "请求尚未完成，请等待结果后再切换页面。" }, confirmations: [] };
  const confirmations = [];
  const guards = forHost ? [...settingsView.guards, ...settingsView.hostLeaveGuards] : settingsView.guards;
  for (const guard of guards) {
    try {
      const decision = guard();
      if (decision?.kind === "block") return { block: decision, confirmations: [] };
      if (decision?.kind === "confirm") confirmations.push(decision);
    } catch (_) {
      return { block: { kind: "block", message: "无法确认当前操作状态，请先核对页面结果。" }, confirmations: [] };
    }
  }
  return { block: null, confirmations };
}
function settingsNavigationDecision() {
  const { block, confirmations } = inspectSettingsNavigation();
  if (block) return block;
  for (const decision of confirmations) {
    if (!window.confirm(decision.message))
      return { kind: "block", message: "已保留当前页面及未保存的修改。" };
  }
  return null;
}
function beginSettingsView() {
  const previous = settingsView;
  previous.active = false;
  previous.reader?.abort();
  for (const cleanup of [...previous.cleanups]) {
    try { cleanup(); } catch (_) { /* Display cleanup must not affect background owners. */ }
  }
  previous.cleanups.clear();
  previous.guards.clear();
  previous.hostLeaveGuards.clear();
  settingsView = createSettingsView();
  return captureSettingsView();
}
if (typeof window !== "undefined") window.addEventListener?.("pagehide", () => {
  discardSettingsReadFlights();
  settingsView.active = false;
  settingsView.reader?.abort();
  for (const cleanup of [...settingsView.cleanups]) {
    try { cleanup(); } catch (_) {}
  }
  settingsView.cleanups.clear();
  settingsView.guards.clear();
  settingsView.hostLeaveGuards.clear();
});
const api = async (url, options = {}) => {
  const { settingsViewOwned = true, ...requestOptions } = options;
  const view = settingsViewOwned ? settingsView : null;
  const method = String(options.method || "GET").toUpperCase();
  const reading = method === "GET" || method === "HEAD";
  if (!reading && view) discardSettingsReadFlights();
  const controller = reading && typeof AbortController === "function" ? new AbortController() : null;
  const signals = controller ? [view?.reader?.signal, options.signal].filter(Boolean) : [];
  const abort = () => controller?.abort();
  for (const signal of signals) {
    if (signal.aborted) abort();
    else signal.addEventListener("abort", abort, { once: true });
  }
  if (!reading && view) view.mutations++;
  const headers = { ...(options.headers || {}) };
  if (accessToken) headers["X-Yichen-Embed-Token"] = accessToken;
  try {
    const response = await fetch(url, { ...requestOptions, headers, ...(controller ? { signal: controller.signal } : {}) });
    const data = await response.json();
    if (reading && view && (!view.active || view !== settingsView)) {
      const error = new Error("设置页面已切换，本次读取不再显示。");
      error.name = "AbortError";
      throw error;
    }
    if (!response.ok)
      throw new Error(data.error + ": " + (data.message || "request failed"));
    return data;
  } finally {
    if (!reading && view) view.mutations--;
    for (const signal of signals) signal.removeEventListener("abort", abort);
  }
};
const shellApi = (url, options = {}) => api(url, { ...options, settingsViewOwned: false });

// Sibling pages can join the same in-flight owner read. Never retain the result.
async function readSiblingSettings(url) {
  if (!Object.hasOwn(settingsReadFamilies, url) || typeof AbortController !== "function"
      || typeof v3View === "undefined" || settingsReadFamily(v3View) !== settingsReadFamilies[url]) return api(url);
  const scope = captureSettingsView();
  let flight = settingsReadFlights.get(url);
  if (!flight) {
    const controller = new AbortController();
    let timedOut = false;
    const timeout = setTimeout(() => { timedOut = true; controller.abort(); }, 15000);
    const clear = () => {
      clearTimeout(timeout);
      if (settingsReadFlights.get(url) === flight) settingsReadFlights.delete(url);
    };
    const result = api(url, { settingsViewOwned: false, signal: controller.signal }).catch(error => {
      if (timedOut) throw new Error("读取设置超时，请重试。");
      throw error;
    }).finally(clear);
    flight = { controller, result };
    settingsReadFlights.set(url, flight);
  }
  const result = await flight.result;
  if (!scope.isCurrent() || flight.controller.signal.aborted) {
    const error = new Error("设置页面已切换，本次读取不再显示。");
    error.name = "AbortError";
    throw error;
  }
  return typeof structuredClone === "function" ? structuredClone(result) : JSON.parse(JSON.stringify(result));
}
const escapeHtml = (value) =>
  String(value ?? "").replace(
    /[&<>"']/g,
    (c) =>
      ({
        "&": "&amp;",
        "<": "&lt;",
        ">": "&gt;",
        '"': "&quot;",
        "'": "&#39;",
      })[c],
  );
function updateAssistantAppearance(appearance) {
  if (!appearance || typeof appearance.ai_name !== "string") return;
  assistantName = appearance.ai_name;
  const avatar = typeof appearance.avatar_data_url === "string" ? appearance.avatar_data_url : "";
  assistantAvatarAttr = avatar ? `src="${escapeHtml(avatar)}"` : "";
  const head = byId("floatChatHead");
  const title = head?.querySelector("strong");
  if (title) title.textContent = assistantName;
  const brand = document.querySelector(".brandLine");
  const brandTitle = brand?.querySelector("strong");
  if (brandTitle) brandTitle.textContent = "yichen / " + assistantName;
  let brandAvatar = brand?.querySelector(".brandAvatar");
  if (brand && avatar && !brandAvatar) {
    brandAvatar = document.createElement("img");
    brandAvatar.className = "brandAvatar";
    brandAvatar.alt = "";
    brand.prepend(brandAvatar);
  }
  for (const image of [head?.querySelector(".floatChatAvatar"), brandAvatar]) {
    if (!image) continue;
    if (avatar) image.src = avatar;
    else image.removeAttribute("src");
  }
  if (!avatar && brandAvatar) brandAvatar.remove();
  const floatingInput = byId("floatChatText"), chatInput = byId("text");
  if (floatingInput) floatingInput.placeholder = "向 " + assistantName + " 发送消息";
  if (chatInput) chatInput.placeholder = "输入发送给 " + assistantName + " 的当前消息";
  document.querySelector("nav")?.setAttribute("aria-label", assistantName + "页面");
}
const jsonBody = (value) => ({
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify(value),
});
const routeLabel = (r) => `${r.channel_id} / ${r.model_id} (${r.provider_id})`;
const routeValue = (r) => JSON.stringify([r.channel_id, r.model_id]);
const parseRouteValue = (value) => {
  const parsed = JSON.parse(value);
  if (
    !Array.isArray(parsed) ||
    parsed.length !== 2 ||
    parsed.some((item) => typeof item !== "string" || !item)
  )
    throw new Error("模型路由值无效");
  return parsed;
};
const lineBreak = String.fromCharCode(10);
const pageLabels = {
  "/": "内部活动",
  "/channels": "星核熔炉渠道",
  "/chat": "原生对话",
  "/sequence": "序轨协议",
  "/napcat": "QQ 渠道配置",
  "/onebot": "OneBot 设置",
  "/settings": "内部活动",
  "/trace": "中枢设置",
  "/hub": "基础人格",
  "/terminal": "中枢设置",
  "/automation": "自动化任务",
  "/xingshi": "星识云图",
  "/xingshi/data": "星识数据",
  "/governance": "身份与权限",
};
const navPath = ["/", "/settings", "/trace", "/terminal"].includes(path)
  ? "/settings"
  : path;
document.querySelectorAll("nav a").forEach((link) => {
  if (link.getAttribute("href") === navPath)
    link.setAttribute("aria-current", "page");
});
if (embedded) {
  document.querySelectorAll("nav a").forEach((link) =>
    link.addEventListener("click", (event) => {
      event.preventDefault();
      location.href = link.getAttribute("href") + location.hash;
    }),
  );
}
const currentPageContext = () => ({
  page_path: path,
  page_name: pageLabels[path] || "北辰中枢前端",
  frontend_surface: "native_web_floating_chat",
});
const floatingDeliveryText = (delivery) => {
  const items = delivery?.response?.items || [];
  const text = items
    .map((item) => item.text || item.content || JSON.stringify(item))
    .filter(Boolean)
    .join(lineBreak);
  return text || JSON.stringify(delivery?.response || {}, null, 2);
};
const waitFloatingResponse = async (runId, addLine) => {
  const consumer = "native-floating-ui-" + runId;
  for (let attempt = 0; attempt < 120; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 500));
    const result = await shellApi(
      "/api/responses?consumer_id=" +
        encodeURIComponent(consumer) +
        "&limit=10&run_id=" +
        encodeURIComponent(runId),
    );
    if (!result.deliveries.length) continue;
    for (const delivery of result.deliveries) {
      addLine(assistantName, floatingDeliveryText(delivery));
      await shellApi(
        "/api/responses/ack",
        jsonBody({
          response_id: delivery.response.response_id,
          consumer_id: consumer,
          lease_id: delivery.lease_id,
        }),
      );
    }
    return;
  }
  addLine("系统", "等待回复超时。run " + runId + " 未在全局对话框领取到响应。");
};
function initFloatingChat() {
  const panel = byId("floatChat"),
    head = byId("floatChatHead"),
    resize = byId("floatChatResize");
  const log = byId("floatChatLog"),
    input = byId("floatChatText"),
    send = byId("floatChatSend"),
    label = byId("floatPageLabel");
  if (!panel || !head || !resize || !log || !input || !send) return;
  label.textContent = settingsDisplayPageLabel();
  try {
    const saved = JSON.parse(
      localStorage.getItem("beichen_float_chat") || "{}",
    );
    if (saved.left != null) {
      panel.style.left = saved.left + "px";
      panel.style.right = "auto";
    }
    if (saved.top != null) {
      panel.style.top = saved.top + "px";
      panel.style.bottom = "auto";
    }
    if (saved.width) panel.style.width = saved.width + "px";
    if (saved.height) panel.style.height = saved.height + "px";
  } catch (error) {}
  const save = () => {
    const rect = panel.getBoundingClientRect();
    localStorage.setItem(
      "beichen_float_chat",
      JSON.stringify({
        left: Math.round(rect.left),
        top: Math.round(rect.top),
        width: Math.round(rect.width),
        height: Math.round(rect.height),
      }),
    );
  };
  const addLine = (who, text) => {
    const item = document.createElement("div");
    item.className = "message " + (who === "我" ? "user" : "assistant");
    item.innerHTML =
      "<strong>" +
      escapeHtml(who) +
      '</strong> <span class="mini muted">' +
      escapeHtml(new Date().toLocaleTimeString()) +
      "</span>" +
      lineBreak +
      escapeHtml(text);
    log.appendChild(item);
    while (log.children.length > 80) log.removeChild(log.firstChild);
    log.scrollTop = log.scrollHeight;
  };
  head.onpointerdown = (event) => {
    const rect = panel.getBoundingClientRect(),
      start = {
        x: event.clientX,
        y: event.clientY,
        left: rect.left,
        top: rect.top,
      };
    head.setPointerCapture(event.pointerId);
    head.onpointermove = (move) => {
      panel.style.left =
        Math.max(0, start.left + move.clientX - start.x) + "px";
      panel.style.top = Math.max(0, start.top + move.clientY - start.y) + "px";
      panel.style.right = "auto";
      panel.style.bottom = "auto";
    };
    head.onpointerup = () => {
      head.onpointermove = null;
      head.onpointerup = null;
      save();
    };
  };
  resize.onpointerdown = (event) => {
    event.stopPropagation();
    const rect = panel.getBoundingClientRect(),
      start = {
        x: event.clientX,
        y: event.clientY,
        w: rect.width,
        h: rect.height,
      };
    resize.setPointerCapture(event.pointerId);
    resize.onpointermove = (move) => {
      panel.style.width =
        Math.max(280, start.w + move.clientX - start.x) + "px";
      panel.style.height =
        Math.max(260, start.h + move.clientY - start.y) + "px";
    };
    resize.onpointerup = () => {
      resize.onpointermove = null;
      resize.onpointerup = null;
      save();
    };
  };
  const submit = async () => {
    const text = input.value.trim();
    if (!text) return;
    input.value = "";
    input.disabled = true;
    send.disabled = true;
    addLine("我", text);
    const pageContext = currentPageContext();
    const pageLabel = settingsDisplayPageLabel();
    try {
      const submitted = await shellApi(
        "/api/chat",
        jsonBody({
          text,
          session_id: "native-frontend",
          actor_id: "native-floating-user",
          page_context: pageContext,
        }),
      );
      addLine(
        "系统",
        "已提交 run " +
          submitted.run_id +
          "。当前页面：" +
        pageLabel,
      );
      await waitFloatingResponse(submitted.run_id, addLine);
    } catch (error) {
      addLine("系统", error.message);
    } finally {
      input.disabled = false;
      send.disabled = false;
      input.focus();
    }
  };
  send.onclick = submit;
  input.onkeydown = (event) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      submit();
    }
  };
}
