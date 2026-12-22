let v3View = new URLSearchParams(location.search).get("v3") || "";
const canonicalV3View = (view) =>
  ["persona-work-state", "persona-prompts"].includes(view) ? "persona-main" : view;
v3View = canonicalV3View(v3View);
const v3Routes = {
  "basic-status": "/settings",
  "basic-debug": "/settings",
  "basic-errors": "/terminal",
  "persona-main": "/hub",
  "persona-work-state": "/hub",
  "persona-runtime": "/hub",
  "persona-memes": "/hub",
  "persona-prompts": "/hub",
  "model-home": "/channels",
  "model-chat": "/channels",
  "model-vision": "/channels",
  "model-stt": "/channels",
  "model-tts": "/channels",
  "model-embedding": "/channels",
  "model-rerank": "/channels",
  "model-image_generation": "/channels",
  "model-video_generation": "/channels",
  "model-ocr": "/channels",
  "model-search": "/channels",
  "model-external-cli": "/channels",
  "sequence-home": "/sequence",
  "sequence-details": "/sequence",
  "sequence-canvas": "/sequence",
  "sequence-development": "/sequence",
  "xingshi-overview": "/xingshi",
  "xingshi-canvas": "/xingshi",
  "xingshi-notes": "/xingshi/data",
  "xingshi-memory-formal": "/xingshi/data",
  "xingshi-memory-events": "/xingshi/data",
  "xingshi-cognition-long": "/xingshi/data",
  "xingshi-cognition-week": "/xingshi/data",
  "xingshi-cognition-month": "/xingshi/data",
  "xingshi-cognition-year": "/xingshi/data",
  "xingshi-social-people": "/xingshi/data",
  "xingshi-social-relationships": "/xingshi/data",
  "xingshi-social-permissions": "/xingshi/data",
  "xingshi-social-members": "/xingshi/data",
  "xingshi-social-admins": "/governance",
  "xingshi-social-governance": "/governance",
  "xingshi-social-index": "/xingshi/data",
  "xingshi-temporary": "/xingshi/data",
  "external-framework": "/onebot",
  "qq-connection": "/napcat",
  "qq-reply": "/napcat",
  "qq-routing": "/napcat",
  "qq-diagnostics": "/napcat",
  "automation-system": "/automation",
  "automation-free": "/automation",
};
const v3Sections = {
  basic: {
    label: "基本信息",
    defaultView: "basic-status",
    groups: [
      {
        label: "基本信息",
        items: [
          ["basic-status", "状态概览", 2],
          ["basic-debug", "调试（debug）设置", 2],
          ["basic-errors", "运行与错误日志", 2],
        ],
      },
    ],
  },
  forge: {
    label: "模型设置（星核熔炉）",
    defaultView: "persona-main",
    groups: [
      {
        label: "人格设置",
        items: [
          ["persona-main", "基础人格", 3],
          ["persona-runtime", "运行参数", 3],
          ["persona-memes", "北辰中枢（AI）表情库", 3],
        ],
      },
      {
        label: "模型服务",
        items: [
          ["model-home", "模型概览", 3],
          ["model-chat", "对话服务", 3],
          ["model-vision", "图像理解服务", 3],
          ["model-stt", "语音识别服务", 3],
          ["model-tts", "语音合成服务", 3],
          ["model-embedding", "向量化服务（Embedding）", 3],
          ["model-rerank", "搜索结果重排服务（Rerank）", 3],
          ["model-image_generation", "图像生成服务", 3],
          ["model-video_generation", "视频生成服务", 3],
          ["model-ocr", "文字识别服务（OCR）", 3],
          ["model-search", "搜索服务", 3],
        ],
      },
      ...(embedded ? [{ label: "外部智能体", items: [["model-external-cli", "接入命令行助手（CLI）", 3]] }] : []),
    ],
  },
  sequence: {
    label: "工具与技能（序轨协议）",
    defaultView: "sequence-home",
    groups: [
      {
        label: "工具与技能（序轨协议）",
        items: [
          ["sequence-home", "工具与技能概览", 2],
          ["sequence-details", "资源目录", 2],
          ["sequence-canvas", "技能（Skill）", 2],
          ["sequence-development", "使用记录与提醒", 2],
        ],
      },
    ],
  },
  xingshi: {
    label: "记忆与认知（星识云图）",
    defaultView: "xingshi-overview",
    groups: [
      {
        label: "记忆与认知（星识云图）",
        items: [
          ["xingshi-overview", "认知整理", 2],
          ["xingshi-canvas", "认知流程图", 2],
          ["xingshi-notes", "笔记", 2],
        ],
      },
      {
        label: "记忆库",
        items: [
          ["xingshi-memory-formal", "正式记忆", 3],
          ["xingshi-memory-events", "事件库", 3],
        ],
      },
      {
        label: "认知与总结",
        items: [
          ["xingshi-cognition-long", "长期认知", 3],
          ["xingshi-cognition-week", "周记", 3],
          ["xingshi-cognition-month", "月记", 3],
          ["xingshi-cognition-year", "年记", 3],
        ],
      },
      {
        label: "人物与关系",
        items: [
          ["xingshi-social-people", "人物与关联账号", 3],
          ["xingshi-social-relationships", "组织与社会关系", 3],
          ["xingshi-social-permissions", "权限组", 3],
          ["xingshi-social-members", "成员分组", 3],
          ["xingshi-social-admins", "核心管理员", 3],
          ["xingshi-social-governance", "提案与投票", 3],
          ["xingshi-social-index", "人物、关系与身份查询", 3],
        ],
      },
      { label: "临时知识", items: [["xingshi-temporary", "临时知识", 2]] },
    ],
  },
  external: {
    label: "外部渠道",
    defaultView: "external-framework",
    groups: [
      { label: "易辰原生框架对话设置", items: [["external-framework", "易辰原生框架对话设置", 2]] },
      {
        label: "QQ",
        items: [
          ["qq-connection", "连接与账号", 3],
          ["qq-reply", "消息回复规则", 3],
          ["qq-routing", "路由（收发与访问）规则", 3],
          ["qq-diagnostics", "运行诊断", 3],
        ],
      },
    ],
  },
  automation: {
    label: "自动任务",
    defaultView: "automation-system",
    groups: [
      { label: "已登记的系统任务", items: [["automation-system", "已登记的系统任务", 2]] },
      { label: "自定义计划", items: [["automation-free", "自定义计划", 2]] },
    ],
  },
};
if (!v3View) {
  v3View =
    {
      "/": "basic-status",
      "/settings": "basic-status",
      "/trace": "basic-errors",
      "/terminal": "basic-errors",
      "/hub": "persona-main",
      "/channels": "model-home",
      "/sequence": "sequence-home",
      "/xingshi": "xingshi-overview",
      "/xingshi/data": "xingshi-memory-formal",
      "/governance": "xingshi-social-permissions",
      "/napcat": "qq-connection",
      "/onebot": "external-framework",
      "/automation": "automation-system",
    }[path] || "";
}
const v3Category = () => {
  if (v3View.startsWith("basic-")) return "basic";
  if (v3View.startsWith("persona-") || v3View.startsWith("model-"))
    return "forge";
  if (v3View.startsWith("sequence-")) return "sequence";
  if (v3View.startsWith("xingshi-")) return "xingshi";
  if (v3View === "external-framework" || v3View.startsWith("qq-"))
    return "external";
  if (v3View.startsWith("automation-")) return "automation";
  if (["/", "/settings", "/trace", "/terminal", "/hub"].includes(path))
    return "basic";
  if (path === "/channels") return "forge";
  if (path === "/sequence") return "sequence";
  if (path === "/xingshi" || path === "/xingshi/data" || path === "/governance")
    return "xingshi";
  if (path === "/napcat" || path === "/onebot") return "external";
  if (path === "/automation") return "automation";
  return null;
};
// Keep the floating chat's page context independent of the visible settings names.
function settingsDisplayPageLabel() {
  if (path === "/channels") return v3Sections.forge.label;
  if (path === "/sequence") return v3Sections.sequence.label;
  if (path === "/xingshi") return v3Sections.xingshi.label;
  if (path === "/automation") return v3Sections.automation.label;
  return {
    "/": "任务与运行状态",
    "/settings": "任务与运行状态",
    "/trace": "运行与错误日志",
    "/terminal": "运行与错误日志",
    "/onebot": "易辰原生框架对话设置",
  }[path] || pageLabels[path] || path;
}
const v3Href = (view) => {
  view = canonicalV3View(view);
  const target = v3Routes[view] || "/settings";
  const token =
    embedded && accessToken
      ? "#access_token=" + encodeURIComponent(accessToken)
      : "";
  return target + "?v3=" + encodeURIComponent(view) + token;
};
const goV3 = (view) => {
  return navigateSettingsView(view);
};
const v3SectionIcons = {
  basic: "activity", forge: "flask", sequence: "workflow",
  xingshi: "brain", external: "messages", automation: "calendar",
};
const v3DirectoryCategories = Object.keys(v3Sections);
const v3DirectoryFolds = new Map();
const v3DirectoryFragmentKey = "settings_directory";

function readV3DirectoryPresentation() {
  if (!embedded || !accessToken) return 0;
  const fragment = new URLSearchParams((location.hash || "").slice(1));
  if (fragment.get("access_token") !== accessToken) return 0;
  const match = /^v1\.([01-]+)\.(\d{1,5})$/.exec(fragment.get(v3DirectoryFragmentKey) || "");
  if (!match || match[1].length !== v3DirectoryCategories.length) return 0;
  v3DirectoryCategories.forEach((key, index) => {
    const state = match[1][index];
    if (state !== "-") v3DirectoryFolds.set(key, state === "1");
  });
  return Number(match[2]);
}

function writeV3DirectoryPresentation(fragment) {
  const directory = app.parentElement?.querySelector(".v3DirectoryItems");
  if (!directory) return;
  // This follows only this iframe's document navigation. No storage or view data crosses the boundary.
  const states = v3DirectoryCategories.map(key => {
    const fold = directory.querySelector(`[data-settings-directory-category="${key}"]`);
    return fold?.open ? "1" : v3DirectoryFolds.has(key) ? "0" : "-";
  }).join("");
  const scroll = Math.min(99999, Math.max(0, Math.round(directory.scrollTop)));
  fragment.set(v3DirectoryFragmentKey, `v1.${states}.${scroll}`);
}

function initV3Navigation() {
  if (!v3View || !v3Category()) return;
  document.body.classList.add("v3-shell", "settings-standard");
  const chrome = document.querySelector("body>header");
  if (embedded) chrome?.remove();
  else chrome?.querySelector("nav")?.remove();
}
function v3DirectoryMarkup(category) {
  const section = v3Sections[category];
  if (!section) return "";
  return section.groups
    .map(
      (group) =>
        `<div class="settings-nav-group">${group.label === section.label || (group.items.length === 1 && group.items[0][1] === group.label) ? "" : `<p class="settings-nav-label">${escapeHtml(group.label)}</p>`}${group.items
          .map(([view, label]) => settingsNativeNavItem(view, label, v3Href(view), v3View === view))
          .join("")}</div>`,
    )
    .join("") + (category === "external" && embedded ? '<div data-channel-plugin-navigation hidden></div>' : "");
}

// No plugin route is registered here. These buttons request presentation by
// the authenticated outer host; there is no page body, handle or command IPC.
function installChannelPluginNavigation() {
  if (!embedded || window.parent === window) return;
  const projection = app.parentElement?.querySelector("[data-channel-plugin-navigation]");
  if (!projection) return;
  const requestSource = "yichen.beichen.channel_plugin_presentation";
  const responseSource = "yichen.desktop.channel_plugin_presentation";
  let origin = null, nonce = null, requested = false;
  const send = (kind, fields = {}) => {
    if (origin !== null && nonce !== null) window.parent.postMessage(
      { source: requestSource, version: 1, nonce, kind, ...fields }, origin);
  };
  const requestIfVisible = () => {
    const externalFold = projection.closest('[data-settings-directory-category="external"]');
    if ((v3Category() !== "external" && !externalFold?.open) || requested) return;
    if (nonce === null) {
      const hostOrigin = typeof xingshiFormalParentOrigin === "undefined" ? null : xingshiFormalParentOrigin;
      if (hostOrigin) window.parent.postMessage({ source: requestSource, version: 1, kind: "hello" }, hostOrigin);
      return;
    }
    requested = true;
    send("catalog");
  };
  const receive = event => {
    if (event.source !== window.parent || !event.origin || event.origin === "null") return;
    const message = event.data;
    if (!message || message.source !== responseSource || message.version !== 1) return;
    if (message.kind === "ready" && typeof message.nonce === "string" && /^[a-f0-9-]{36}$/.test(message.nonce)) {
      if (origin === event.origin && nonce === message.nonce) return;
      origin = event.origin;
      nonce = message.nonce;
      projection.hidden = true;
      projection.replaceChildren();
      requested = false;
      requestIfVisible();
      return;
    }
    if (event.origin !== origin || message.nonce !== nonce || message.kind !== "catalog" ||
        !Array.isArray(message.pages) || message.pages.length > 1024) return;
    const id = value => typeof value === "string" && /^[a-z][a-z0-9_.-]{0,127}$/.test(value);
    const pages = message.pages.filter(item => item && id(item.plugin_id) && id(item.page_id)
      && typeof item.package_digest === "string" && /^[a-f0-9]{64}$/.test(item.package_digest)
      && typeof item.label === "string" && item.label.trim() && item.label.length <= 324);
    projection.replaceChildren();
    projection.hidden = pages.length === 0 && message.unavailable !== true;
    if (projection.hidden) return;
    projection.className = "settings-nav-group";
    const heading = document.createElement("p");
    heading.className = "settings-nav-label";
    heading.textContent = "渠道插件";
    projection.append(heading);
    if (message.unavailable === true) {
      const status = document.createElement("button");
      status.type = "button";
      status.className = "settings-nav-item";
      status.textContent = "重新读取渠道插件";
      status.onclick = () => { requested = false; requestIfVisible(); };
      projection.append(status);
    }
    for (const item of pages) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "settings-nav-item";
      const label = document.createElement("span");
      label.textContent = item.label;
      button.append(label);
      button.onclick = () => {
        if (!canLeaveSettingsView()) return;
        send("open", { plugin_id: item.plugin_id, package_digest: item.package_digest, page_id: item.page_id });
      };
      projection.append(button);
    }
  };
  window.addEventListener("message", receive);
  // The formal bridge saves its origin after dispatching the scope event.
  window.addEventListener("xingshi-formal-display-scope", () => queueMicrotask(requestIfVisible));
  app.parentElement?.querySelector('[data-settings-directory-category="external"]')?.addEventListener("toggle", requestIfVisible);
  document.addEventListener("yichen-channel-plugin-navigation", requestIfVisible);
  requestIfVisible();
}
function setV3DirectoryOpen(directory, open, restoreFocus = false) {
  directory.classList.toggle("open", open);
  const toggle = directory.querySelector(".v3DirectoryToggle");
  toggle.setAttribute("aria-expanded", String(open));
  if (restoreFocus && directory.contains(document.activeElement)) toggle.focus({ preventScroll: true });
}
function mountV3PageFrame() {
  if (!v3View) return;
  const category = v3Category();
  const parent = app.parentElement;
  if (!category || !parent) return;
  if (parent.classList.contains("v3PageFrame")) {
    updateV3Directory(parent.querySelector(".v3Directory"), category);
    return;
  }
  const frame = document.createElement("div");
  frame.className = "v3PageFrame settings-layout";
  const directory = document.createElement("aside");
  directory.className = "v3Directory settings-sidebar";
  directory.setAttribute("aria-label", "北辰中枢设置目录");
  const scroll = readV3DirectoryPresentation();
  if (!v3DirectoryFolds.has(category)) v3DirectoryFolds.set(category, true);
  directory.innerHTML = `<button class="v3DirectoryToggle settings-directory-toggle" type="button" aria-label="设置目录" aria-expanded="false" aria-controls="beichenSettingsDirectory"><span data-settings-directory-title></span>${settingsNativeIcon("down")}</button><nav class="v3DirectoryItems settings-nav" id="beichenSettingsDirectory" aria-label="设置目录">${v3DirectoryCategories.map(key => settingsNativeNavFold(key, v3Sections[key].label, v3SectionIcons[key], v3DirectoryMarkup(key), v3DirectoryFolds.get(key) === true)).join("")}</nav>`;
  const nav = directory.querySelector(".v3DirectoryItems");
  nav?.addEventListener("toggle", event => {
    const key = event.target.dataset?.settingsDirectoryCategory;
    if (Object.hasOwn(v3Sections, key)) v3DirectoryFolds.set(key, event.target.open);
  }, true);
  directory.querySelector(".v3DirectoryToggle").onclick = () => setV3DirectoryOpen(directory, !directory.classList.contains("open"));
  directory.onkeydown = event => {
    if (event.key === "Escape" && directory.classList.contains("open")) {
      event.preventDefault();
      setV3DirectoryOpen(directory, false, true);
    }
  };
  // Keep the loader-owned #app stable so refreshes cannot replace the directory.
  app.classList.add("v3PageContent", "settings-page");
  app.setAttribute("role", "region");
  parent.replaceChild(frame, app);
  frame.append(directory, app);
  updateV3Directory(directory, category);
  if (nav && scroll > 0) nav.scrollTop = scroll;
}

function updateV3Directory(directory, category = v3Category()) {
  if (!directory || !v3Sections[category]) return;
  if (!v3DirectoryFolds.has(category)) {
    v3DirectoryFolds.set(category, true);
    const fold = directory.querySelector(`[data-settings-directory-category="${category}"]`);
    if (fold) fold.open = true;
  }
  directory.querySelectorAll?.("[data-settings-view]").forEach(link => {
    const selected = link.dataset.settingsView === v3View;
    if (selected) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  });
  const current = v3Sections[category].groups.flatMap(group => group.items).find(item => item[0] === v3View);
  const title = directory.querySelector("[data-settings-directory-title]");
  const label = current?.[1] || v3Sections[category].label;
  if (title) title.textContent = label;
  directory.querySelector(".v3DirectoryToggle")?.setAttribute("aria-label", "设置目录：" + label);
  app.setAttribute("aria-label", label);
  if (category === "external" && embedded) document.dispatchEvent(new Event("yichen-channel-plugin-navigation"));
}

// Only settings loaders with a display-scope contract may remain in this document.
const persistentSettingsViews = new Set([
  "basic-status", "basic-debug", "basic-errors", "persona-main", "persona-runtime",
  "model-home", "model-chat", "model-vision", "model-stt", "model-tts",
  "model-embedding", "model-rerank", "model-image_generation", "model-video_generation", "model-ocr", "model-search", "model-external-cli", "sequence-home", "sequence-development",
  "xingshi-overview", "xingshi-canvas", "external-framework",
  "qq-connection", "qq-reply", "qq-routing", "qq-diagnostics",
  "automation-system", "automation-free",
]);
let settingsNavigationInstalled = false;
let settingsNavigationUrl = "";
let settingsNavigationIndex = 0;
let settingsHistoryRecovery = null;
let settingsNavigationLoadingLabel = null;
let settingsNavigationRetired = false;
const settingsHistoryState = (index) => ({
  ...(history.state && typeof history.state === "object" ? history.state : {}),
  beichenSettingsNavigationIndex: index,
});
function settingsNavigationNotice(message) {
  const frame = app.parentElement;
  if (!frame?.classList.contains("v3PageFrame")) return;
  let notice = frame.querySelector("#settingsNavigationNotice");
  if (!notice && !message) return;
  if (!notice) {
    notice = document.createElement("div");
    notice.id = "settingsNavigationNotice";
    notice.className = "settings-status message error settingsNavigationNotice";
    notice.setAttribute("role", "alert");
    frame.append(notice);
  }
  notice.textContent = message || "";
  notice.hidden = !message;
}
function canLeaveSettingsView() {
  if (settingsNavigationRetired) return false;
  const decision = typeof settingsNavigationDecision === "function" ? settingsNavigationDecision() : null;
  if (decision) {
    settingsNavigationNotice(decision.message);
    return false;
  }
  settingsNavigationNotice("");
  return true;
}
const hasSettingsDeepLink = url => [...url.searchParams.keys()].some(key => key !== "v3");
function settingsDocumentHref(url) {
  if (!embedded || window.parent === window || !accessToken) return url.href;
  const fragment = new URLSearchParams(url.hash.slice(1));
  if (fragment.get("access_token") !== accessToken) return url.href;
  const root = document.documentElement;
  const scheme = root.dataset.yichenAppearanceScheme || root.dataset.yichenSettingsSchemeHint;
  if (scheme === "dark" || scheme === "light") fragment.set("settings_scheme", scheme);
  writeV3DirectoryPresentation(fragment);
  url.hash = fragment.toString();
  return url.href;
}
function preserveSettingsDocumentPresentation() {
  const current = settingsDocumentHref(new URL(location.href));
  if (current !== location.href) {
    history.replaceState(history.state, "", current);
    settingsNavigationUrl = current;
  }
}
async function navigateSettingsView(view, { replace = false, force = false, fromHistory = false, historyIndex = null, href = null } = {}) {
  view = canonicalV3View(view);
  if (!Object.hasOwn(v3Routes, view)) return false;
  const canonicalTarget = new URL(v3Href(view), location.href);
  const target = href === null ? canonicalTarget : new URL(href, location.href);
  if (target.origin !== location.origin || target.pathname !== canonicalTarget.pathname) return false;
  if (embedded) target.hash = canonicalTarget.hash;
  const deepLink = hasSettingsDeepLink(target) || hasSettingsDeepLink(new URL(location.href));
  if (!force && !deepLink && view === v3View) {
    if (fromHistory) {
      if (Number.isSafeInteger(historyIndex)) settingsNavigationIndex = historyIndex;
      settingsNavigationUrl = location.href;
    }
    return true;
  }
  if (!canLeaveSettingsView()) {
    if (fromHistory && settingsNavigationUrl) {
      const distance = Number.isSafeInteger(historyIndex) ? settingsNavigationIndex - historyIndex : 0;
      if (distance) {
        settingsHistoryRecovery = settingsNavigationIndex;
        history.go(distance);
      } else history.replaceState(settingsHistoryState(settingsNavigationIndex), "", settingsNavigationUrl);
    }
    return false;
  }
  if (deepLink || !persistentSettingsViews.has(v3View) || !persistentSettingsViews.has(view)
      || typeof renderCurrentSettingsPage !== "function" || typeof beginSettingsView !== "function") {
    preserveSettingsDocumentPresentation();
    location.assign(settingsDocumentHref(target));
    return true;
  }
  const changingView = view !== v3View;
  discardSettingsReadFlights(force ? null : settingsReadFamily(view));
  beginSettingsView();
  // Retain only the outgoing layout, not an interactive view or its credentials.
  const previousContent = [...app.children];
  for (const child of previousContent) child.setAttribute("inert", "");
  for (const input of app.querySelectorAll('input[type="password"],input[type="file"]')) input.value = "";
  // A modal opened with showModal() can escape an ancestor's inert state.
  for (const dialog of app.querySelectorAll("dialog[open]")) dialog.close();
  if (app.contains(document.activeElement)) document.activeElement.blur();
  v3View = view;
  path = v3Routes[view];
  const floatingLabel = document.getElementById?.("floatPageLabel");
  if (floatingLabel && typeof pageLabels !== "undefined") floatingLabel.textContent = settingsDisplayPageLabel();
  if (!fromHistory) {
    if (!replace) settingsNavigationIndex++;
    history[replace ? "replaceState" : "pushState"](settingsHistoryState(settingsNavigationIndex), "", target.href);
  } else if (Number.isSafeInteger(historyIndex)) settingsNavigationIndex = historyIndex;
  settingsNavigationUrl = location.href;
  if (typeof xingshiExternalAccess !== "undefined") xingshiExternalAccess.viewChanged?.();
  mountV3PageFrame();
  if (changingView) {
    const directory = app.parentElement?.querySelector(".v3Directory.open");
    if (directory) setV3DirectoryOpen(directory, false, true);
  }
  await renderCurrentSettingsPage(previousContent, changingView);
  return true;
}
function refreshCurrentSettingsPage() {
  if (hasSettingsDeepLink(new URL(location.href)) || !persistentSettingsViews.has(v3View)) {
    if (!canLeaveSettingsView()) return false;
    preserveSettingsDocumentPresentation();
    location.reload();
    return true;
  }
  return navigateSettingsView(v3View, { replace: true, force: true });
}
function installSettingsNavigation() {
  if (settingsNavigationInstalled || !document.addEventListener || !window.addEventListener) return;
  installChannelPluginNavigation();
  settingsNavigationInstalled = true;
  settingsNavigationUrl = location.href;
  const initialIndex = history.state?.beichenSettingsNavigationIndex;
  if (Number.isSafeInteger(initialIndex)) settingsNavigationIndex = initialIndex;
  history.replaceState(settingsHistoryState(settingsNavigationIndex), "", location.href);
  const frame = app.parentElement;
  if (frame?.classList.contains("v3PageFrame")) {
    const loading = document.createElement("div");
    loading.className = "settingsNavigationLoading";
    loading.setAttribute("role", "status");
    settingsNavigationLoadingLabel = document.createElement("span");
    settingsNavigationLoadingLabel.className = "settings-visually-hidden";
    loading.append(settingsNavigationLoadingLabel);
    frame.append(loading);
  }
  let confirmedDisplayScope;
  window.addEventListener("xingshi-formal-display-scope", () => {
    if (!embedded || settingsNavigationRetired || typeof xingshiFormalDisplayScope === "undefined") return;
    const next = JSON.stringify(xingshiFormalDisplayScope);
    if (confirmedDisplayScope === undefined) {
      if (xingshiFormalDisplayScope !== null) confirmedDisplayScope = next;
      return;
    }
    if (confirmedDisplayScope === next) return;
    settingsNavigationRetired = true;
    discardSettingsReadFlights();
    beginSettingsView();
    if (typeof xingshiExternalAccess !== "undefined") xingshiExternalAccess.presentation?.(false);
    for (const input of document.querySelectorAll('input[type="password"],input[type="file"]')) input.value = "";
    for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
    app.innerHTML = '<p class="message error" role="alert">北辰中枢（AI）的身份或后台实例已变更，请重新打开设置。</p>';
    app.removeAttribute("aria-busy");
    if (settingsNavigationLoadingLabel) settingsNavigationLoadingLabel.textContent = "";
  });
  document.addEventListener("click", event => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const directory = app.parentElement?.querySelector(".v3Directory.open");
    if (directory && !directory.contains(event.target)) setV3DirectoryOpen(directory, false);
    const link = event.target.closest?.("a[href]");
    if (!link || link.target || link.hasAttribute("download")) return;
    const target = new URL(link.href, location.href);
    const view = canonicalV3View(target.searchParams.get("v3") || "");
    if (target.origin !== location.origin || !Object.hasOwn(v3Routes, view) || target.pathname !== v3Routes[view]) return;
    event.preventDefault();
    void navigateSettingsView(view, { href: target.href });
  });
  window.addEventListener("popstate", event => {
    const index = event.state?.beichenSettingsNavigationIndex;
    if (settingsHistoryRecovery !== null && index === settingsHistoryRecovery) {
      settingsHistoryRecovery = null;
      settingsNavigationUrl = location.href;
      return;
    }
    const url = new URL(location.href);
    const defaults = { "/settings": "basic-status", "/hub": "persona-main", "/channels": "model-home", "/napcat": "qq-connection", "/onebot": "external-framework", "/automation": "automation-system" };
    const view = canonicalV3View(url.searchParams.get("v3") || defaults[url.pathname] || "");
    if (Object.hasOwn(v3Routes, view)) void navigateSettingsView(view, { fromHistory: true, historyIndex: index, href: url.href });
  });
}
