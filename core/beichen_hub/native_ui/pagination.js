const DEFAULT_PAGE_SIZE = 20;
const PAGE_SIZE_OPTIONS = [1, 5, 10, 20, 50, 100];

let activeRefreshController = null;
let refreshPagehideBound = false;
const refreshControllerStates = new Map();

function normalizePageState(state, total, pageSizeOptions = PAGE_SIZE_OPTIONS) {
  const pageSize = pageSizeOptions.includes(Number(state.pageSize))
    ? Number(state.pageSize)
    : DEFAULT_PAGE_SIZE;
  const pageCount = Math.max(
    1,
    Math.ceil(Math.max(0, Number(total) || 0) / pageSize),
  );
  const page = Math.min(pageCount, Math.max(1, Number(state.page) || 1));
  return { page, pageSize, pageCount, total: Math.max(0, Number(total) || 0) };
}

function renderPager(host, state, total, onChange, { label = "记录", pageSizeOptions = PAGE_SIZE_OPTIONS, hideSingleItem = false } = {}) {
  if (!host) return;
  const normalized = normalizePageState(state, total, pageSizeOptions);
  Object.assign(state, {
    page: normalized.page,
    pageSize: normalized.pageSize,
  });
  host.hidden = hideSingleItem && normalized.total <= 1;
  if (host.hidden) {
    host.innerHTML = "";
    return;
  }
  host.className = "tablePager v3Pager settings-actions";
  host.innerHTML = `<label>每页 <select data-page-size>${pageSizeOptions.map(
    (size) =>
      `<option value="${size}" ${size === state.pageSize ? "selected" : ""}>${size}</option>`,
  ).join("")}</select> 条</label>
    <span>${escapeHtml(label)} ${normalized.total} 条 · 第 ${normalized.page} / ${normalized.pageCount} 页</span>
    <button type="button" class="secondary iconButton settings-icon-button" data-page-prev title="上一页" aria-label="上一页" ${normalized.page <= 1 ? "disabled" : ""}>‹</button>
    <button type="button" class="secondary iconButton settings-icon-button" data-page-next title="下一页" aria-label="下一页" ${normalized.page >= normalized.pageCount ? "disabled" : ""}>›</button>
    <label>页码 <input data-page-number type="number" min="1" max="${normalized.pageCount}" value="${normalized.page}"></label>
    <button type="button" class="secondary settings-button" data-page-jump>跳转</button><span class="status" data-page-error></span>`;
  const emit = (next) => {
    const previous = { page: normalized.page, pageSize: normalized.pageSize };
    return Promise.resolve()
      .then(() => onChange(next))
      .catch((error) => {
        Object.assign(state, previous);
        const pageSize = host.querySelector("[data-page-size]");
        const pageNumber = host.querySelector("[data-page-number]");
        if (pageSize) pageSize.value = String(previous.pageSize);
        if (pageNumber) pageNumber.value = String(previous.page);
      const errorHost = host.querySelector("[data-page-error]");
      if (errorHost) errorHost.textContent = error.message || String(error);
      });
  };
  host.querySelector("[data-page-size]").onchange = (event) =>
    emit({ page: 1, pageSize: Number(event.target.value) });
  host.querySelector("[data-page-prev]").onclick = () =>
    emit({ page: normalized.page - 1, pageSize: normalized.pageSize });
  host.querySelector("[data-page-next]").onclick = () =>
    emit({ page: normalized.page + 1, pageSize: normalized.pageSize });
  const jump = () => {
    const input = host.querySelector("[data-page-number]");
    const page = Number(input.value);
    if (!Number.isInteger(page) || page < 1 || page > normalized.pageCount) {
      host.querySelector("[data-page-error]").textContent =
        `页码必须为 1 至 ${normalized.pageCount}`;
      return;
    }
    emit({ page, pageSize: normalized.pageSize });
  };
  host.querySelector("[data-page-jump]").onclick = jump;
  host.querySelector("[data-page-number]").onkeydown = (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      jump();
    }
  };
}

function createRefreshController({
  refresh,
  hasDraft = () => false,
  defaultSeconds = 30,
  storageKey = null,
}) {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => () => {} };
  let timer = null,
    running = false,
    host = null;
  const viewKey =
    typeof v3View !== "undefined" && v3View
      ? v3View
      : `${location.pathname}${location.search}`;
  let state = refreshControllerStates.get(viewKey);
  if (!state) {
    state = { enabled: false, seconds: defaultSeconds };
    if (storageKey) {
      try {
        const saved = JSON.parse(sessionStorage.getItem(storageKey) || "{}");
        if (saved.enabled === true) state.enabled = true;
        if (Number.isFinite(Number(saved.seconds)))
          state.seconds = Number(saved.seconds);
      } catch (error) {}
    }
    refreshControllerStates.set(viewKey, state);
  }
  const stop = () => {
    if (timer !== null) clearInterval(timer);
    timer = null;
  };
  const report = (message) => {
    if (!viewScope.isCurrent()) return;
    const status = host?.querySelector("[data-refresh-state]");
    if (status) status.textContent = message;
  };
  const run = async () => {
    if (!viewScope.isCurrent() || running || document.hidden) return false;
    if (typeof xingshiExternalAccess !== "undefined" && xingshiExternalAccess.dataView()
      && !xingshiExternalAccess.available()) {
      report(xingshiExternalAccess.reason());
      return false;
    }
    if (hasDraft()) {
      report("存在未保存修改，已跳过刷新");
      return false;
    }
    running = true;
    try {
      await refresh();
      return true;
    } catch (error) {
      report("刷新失败：" + (error.message || String(error)));
      return false;
    } finally {
      running = false;
    }
  };
  let unregisterCleanup = () => {};
  const dispose = () => {
    stop();
    unregisterCleanup();
    if (activeRefreshController === controller) activeRefreshController = null;
  };
  const controller = { bind: null, stop, dispose, run, viewKey };
  unregisterCleanup = viewScope.onCleanup(dispose);
  const bind = (nextHost) => {
    if (!viewScope.isCurrent()) return;
    if (activeRefreshController && activeRefreshController !== controller)
      activeRefreshController.dispose();
    activeRefreshController = controller;
    host = nextHost;
    const manual = host.querySelector("[data-refresh-now]");
    const automatic = host.querySelector("[data-auto-refresh]");
    const seconds = host.querySelector("[data-refresh-seconds]");
    if (!manual || !automatic || !seconds) return;
    automatic.checked = state.enabled;
    seconds.value = String(state.seconds);
    const configure = () => {
      stop();
      const value = Number(seconds.value);
      if (automatic.checked && (!Number.isFinite(value) || value < 5)) {
        automatic.checked = false;
        report("刷新间隔至少 5 秒");
      }
      state.enabled = automatic.checked;
      state.seconds = Number.isFinite(value) ? value : defaultSeconds;
      if (storageKey)
        sessionStorage.setItem(storageKey, JSON.stringify(state));
      if (state.enabled)
        timer = setInterval(() => {
          void run();
        }, state.seconds * 1000);
    };
    manual.onclick = async () => {
      manual.disabled = true;
      try {
        await run();
      } finally {
        manual.disabled = false;
      }
    };
    automatic.onchange = configure;
    seconds.onchange = configure;
    if (state.enabled) configure();
    if (!refreshPagehideBound) {
      window.addEventListener("pagehide", () => {
        activeRefreshController?.dispose();
        activeRefreshController = null;
      });
      refreshPagehideBound = true;
    }
  };
  controller.bind = bind;
  return controller;
}

const refreshToolbarMarkup = () => `<div class="v3RefreshToolbar settings-actions">
  <button type="button" class="secondary iconButton settings-icon-button" data-refresh-now title="刷新" aria-label="刷新">${typeof settingsNativeIcon === "function" ? settingsNativeIcon("refresh") : "↻"}</button>
  <label class="toggleOption"><input type="checkbox" data-auto-refresh>自动刷新</label>
  <label><input type="number" min="5" step="1" value="30" data-refresh-seconds> 秒</label>
  <span class="v3RefreshState" data-refresh-state></span></div>`;

function bindLocalPager(
  container,
  selector,
  label,
  state = { page: 1, pageSize: DEFAULT_PAGE_SIZE },
) {
  const items = [...container.querySelectorAll(selector)];
  let host = container.querySelector(":scope > .v3LocalPager");
  if (!host) {
    host = document.createElement("div");
    host.className = "v3LocalPager";
    container.append(host);
  }
  const render = () => {
    const normalized = normalizePageState(state, items.length),
      start = (normalized.page - 1) * normalized.pageSize;
    items.forEach((item, index) =>
      item.classList.toggle(
        "hidden",
        index < start || index >= start + normalized.pageSize,
      ),
    );
    renderPager(
      host,
      state,
      items.length,
      (next) => {
        Object.assign(state, next);
        render();
      },
      { label },
    );
  };
  render();
  return state;
}

function ensureV3RefreshToolbar() {
  if (!v3View || app.querySelector(".v3RefreshToolbar")) return;
  const header = app.querySelector(
    ".settings-page-actions,.pageIntro,.settingsPageHeader,.xingshiDataIntro",
  );
  if (!header) return;
  const host = document.createElement("div");
  host.innerHTML = refreshToolbarMarkup();
  const toolbar = host.firstElementChild;
  header.append(toolbar);
  const storageKey = "beichen_v3_auto_refresh:" + v3View;
  let dirty = false;
  app
    .querySelectorAll(
      "input:not([data-auto-refresh]):not([data-refresh-seconds]),textarea,select",
    )
    .forEach((control) =>
      control.addEventListener(
        "input",
        () => {
          dirty = true;
        },
        { once: true },
      ),
    );
  createRefreshController({
    refresh: () => typeof refreshCurrentSettingsPage === "function" ? refreshCurrentSettingsPage() : location.reload(),
    hasDraft: () => dirty,
    storageKey,
  }).bind(toolbar);
}
