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
  "model-search": "/channels",
  "sequence-home": "/sequence",
  "sequence-details": "/sequence",
  "sequence-canvas": "/sequence",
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
    label: "基本信息面板",
    defaultView: "basic-status",
    groups: [
      {
        label: "基本信息面板",
        items: [
          ["basic-status", "状态概览", 2],
          ["basic-debug", "debug控制", 2],
          ["basic-errors", "运行中断与报错日志", 2],
        ],
      },
    ],
  },
  forge: {
    label: "星核熔炉",
    defaultView: "persona-main",
    groups: [
      {
        label: "人格设置",
        items: [
          ["persona-main", "基础人格", 3],
          ["persona-runtime", "运行参数", 3],
          ["persona-memes", "表情包库", 3],
        ],
      },
      {
        label: "模型渠道",
        items: [
          ["model-home", "首页", 3],
          ["model-chat", "对话渠道", 3],
          ["model-vision", "视觉渠道", 3],
          ["model-stt", "语音识别渠道", 3],
          ["model-tts", "语音合成渠道", 3],
          ["model-embedding", "向量渠道", 3],
          ["model-rerank", "重排渠道", 3],
          ["model-search", "搜索渠道", 3],
        ],
      },
    ],
  },
  sequence: {
    label: "序轨协议",
    defaultView: "sequence-home",
    groups: [
      {
        label: "序轨协议",
        items: [
          ["sequence-home", "首页", 2],
          ["sequence-details", "工具与能力详情", 2],
          ["sequence-canvas", "序轨协议画布", 2],
        ],
      },
    ],
  },
  xingshi: {
    label: "星识云图",
    defaultView: "xingshi-overview",
    groups: [
      {
        label: "星识云图",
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
        label: "认知表",
        items: [
          ["xingshi-cognition-long", "长期认知", 3],
          ["xingshi-cognition-week", "周记", 3],
          ["xingshi-cognition-month", "月记", 3],
          ["xingshi-cognition-year", "年记", 3],
        ],
      },
      {
        label: "社会关系表",
        items: [
          ["xingshi-social-people", "人物与渠道身份", 3],
          ["xingshi-social-relationships", "组织与社会关系", 3],
          ["xingshi-social-permissions", "权限组", 3],
          ["xingshi-social-members", "成员分组", 3],
          ["xingshi-social-admins", "核心管理员", 3],
          ["xingshi-social-governance", "治理待办", 3],
          ["xingshi-social-index", "人物关系身份索引", 3],
        ],
      },
      { label: "临时知识", items: [["xingshi-temporary", "临时知识", 2]] },
    ],
  },
  external: {
    label: "外部渠道",
    defaultView: "external-framework",
    groups: [
      { label: "易辰框架", items: [["external-framework", "易辰框架", 2]] },
      {
        label: "QQ",
        items: [
          ["qq-connection", "连接与账号", 3],
          ["qq-reply", "消息回复规则", 3],
          ["qq-routing", "路由控制", 3],
          ["qq-diagnostics", "运行诊断", 3],
        ],
      },
    ],
  },
  automation: {
    label: "自动任务模块",
    defaultView: "automation-system",
    groups: [
      { label: "系统任务", items: [["automation-system", "系统任务", 2]] },
      { label: "自由计划", items: [["automation-free", "自由计划", 2]] },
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
const v3TopCategories = [
  "basic",
  "forge",
  "sequence",
  "xingshi",
  "external",
  "automation",
];
let v3MountedTopNavigation = null;
function initV3Navigation() {
  if (!v3View) return;
  const nav = document.querySelector("body>header nav");
  if (!nav) return;
  const active = v3Category();
  document.body.classList.add("v3-shell");
  nav.className = "v3TopNav";
  nav.setAttribute("aria-label", "北辰中枢设置分类");
  if (nav !== v3MountedTopNavigation) {
    nav.innerHTML = v3TopCategories
      .map((key) => {
        const section = v3Sections[key];
        return `<a href="${v3Href(section.defaultView)}" class="${active === key ? "active" : ""}">${escapeHtml(section.label)}</a>`;
      })
      .join("");
    v3MountedTopNavigation = nav;
  }
  nav.querySelectorAll?.("a").forEach((link, index) => {
    const key = v3TopCategories[index];
    link.dataset.settingsCategory = key;
    const selected = key === active;
    link.classList.toggle("active", selected);
    if (selected) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  });
}
function v3DirectoryMarkup(category) {
  const section = v3Sections[category];
  if (!section) return "";
  return `${section.groups
    .map(
      (group) =>
        `<section class="v3DirectoryGroup">${group.label === section.label || (group.items.length === 1 && group.items[0][1] === group.label) ? "" : `<strong>${escapeHtml(group.label)}</strong>`}${group.items
          .map((item) => {
            const [view, label, depth] = item;
            return `<a href="${v3Href(view)}" data-settings-view="${view}" class="${v3View === view ? "active " : ""}${depth === 3 ? "depth3" : ""}">${escapeHtml(label)}</a>`;
          })
          .join("")}</section>`,
    )
    .join("")}`;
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
  frame.className = "v3PageFrame";
  const directory = document.createElement("aside");
  directory.className = "v3Directory";
  directory.setAttribute("aria-label", v3Sections[category].label + "目录");
  directory.innerHTML = `<button class="v3DirectoryToggle secondary" type="button" aria-expanded="false"><span data-settings-directory-title></span><span aria-hidden="true">⌄</span></button><div class="v3DirectoryItems">${v3TopCategories.map(key => `<div data-settings-directory-category="${key}" ${key === category ? "" : "hidden"}>${v3DirectoryMarkup(key)}</div>`).join("")}</div>`;
  directory.querySelector(".v3DirectoryToggle").onclick = (event) => {
    const expanded = directory.classList.toggle("open");
    event.currentTarget.setAttribute("aria-expanded", String(expanded));
  };
  // Keep the loader-owned #app stable so refreshes cannot replace the directory.
  app.classList.add("v3PageContent");
  parent.replaceChild(frame, app);
  frame.append(directory, app);
  updateV3Directory(directory, category);
}

function updateV3Directory(directory, category = v3Category()) {
  if (!directory || !v3Sections[category]) return;
  directory.setAttribute("aria-label", v3Sections[category].label + "目录");
  directory.querySelectorAll?.("[data-settings-directory-category]").forEach(group => {
    group.hidden = group.dataset.settingsDirectoryCategory !== category;
  });
  directory.querySelectorAll?.("[data-settings-view]").forEach(link => {
    const selected = link.dataset.settingsView === v3View;
    link.classList.toggle("active", selected);
    if (selected) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  });
  const current = v3Sections[category].groups.flatMap(group => group.items).find(item => item[0] === v3View);
  const title = directory.querySelector("[data-settings-directory-title]");
  if (title) title.textContent = current?.[1] || v3Sections[category].label;
}

// Only settings loaders with a display-scope contract may remain in this document.
const persistentSettingsViews = new Set([
  "basic-status", "basic-debug", "basic-errors", "persona-main", "persona-runtime",
  "model-home", "model-chat", "model-vision", "model-stt", "model-tts",
  "model-embedding", "model-rerank", "model-search", "external-framework",
  "qq-connection", "qq-reply", "qq-routing", "qq-diagnostics",
  "automation-system", "automation-free",
]);
let settingsNavigationInstalled = false;
let settingsNavigationUrl = "";
let settingsNavigationIndex = 0;
let settingsHistoryRecovery = null;
const settingsHistoryState = (index) => ({
  ...(history.state && typeof history.state === "object" ? history.state : {}),
  beichenSettingsNavigationIndex: index,
});
function settingsNavigationNotice(message) {
  const header = document.querySelector("body>header");
  if (!header) return;
  let notice = header.querySelector("#settingsNavigationNotice");
  if (!notice) {
    notice = document.createElement("div");
    notice.id = "settingsNavigationNotice";
    notice.className = "message error settingsNavigationNotice";
    notice.setAttribute("role", "alert");
    header.append(notice);
  }
  notice.textContent = message || "";
  notice.hidden = !message;
}
function canLeaveSettingsView() {
  const decision = typeof settingsNavigationDecision === "function" ? settingsNavigationDecision() : null;
  if (decision) {
    settingsNavigationNotice(decision.message);
    return false;
  }
  settingsNavigationNotice("");
  return true;
}
async function navigateSettingsView(view, { replace = false, force = false, fromHistory = false, historyIndex = null } = {}) {
  view = canonicalV3View(view);
  if (!Object.hasOwn(v3Routes, view)) return false;
  if (!force && view === v3View) {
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
  const target = v3Href(view);
  if (!persistentSettingsViews.has(v3View) || !persistentSettingsViews.has(view)
      || typeof renderCurrentSettingsPage !== "function" || typeof beginSettingsView !== "function") {
    location.assign(target);
    return true;
  }
  beginSettingsView();
  v3View = view;
  path = v3Routes[view];
  const floatingLabel = document.getElementById?.("floatPageLabel");
  if (floatingLabel && typeof pageLabels !== "undefined") floatingLabel.textContent = pageLabels[path] || path;
  if (!fromHistory) {
    if (!replace) settingsNavigationIndex++;
    history[replace ? "replaceState" : "pushState"](settingsHistoryState(settingsNavigationIndex), "", target);
  } else if (Number.isSafeInteger(historyIndex)) settingsNavigationIndex = historyIndex;
  settingsNavigationUrl = location.href;
  initV3Navigation();
  mountV3PageFrame();
  app.innerHTML = '<div class="status settingsPageLoading" role="status" aria-live="polite">正在读取设置页面…</div>';
  await renderCurrentSettingsPage();
  return true;
}
function refreshCurrentSettingsPage() {
  return navigateSettingsView(v3View, { replace: true, force: true });
}
function installSettingsNavigation() {
  if (settingsNavigationInstalled || !document.addEventListener || !window.addEventListener) return;
  settingsNavigationInstalled = true;
  settingsNavigationUrl = location.href;
  const initialIndex = history.state?.beichenSettingsNavigationIndex;
  if (Number.isSafeInteger(initialIndex)) settingsNavigationIndex = initialIndex;
  history.replaceState(settingsHistoryState(settingsNavigationIndex), "", location.href);
  document.addEventListener("click", event => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const link = event.target.closest?.("a[href]");
    if (!link || link.target || link.hasAttribute("download")) return;
    const target = new URL(link.href, location.href);
    const view = canonicalV3View(target.searchParams.get("v3") || "");
    if (target.origin !== location.origin || !Object.hasOwn(v3Routes, view) || target.pathname !== v3Routes[view]) return;
    event.preventDefault();
    void navigateSettingsView(view);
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
    if (Object.hasOwn(v3Routes, view)) void navigateSettingsView(view, { fromHistory: true, historyIndex: index });
  });
}
