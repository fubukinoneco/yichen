const searchSettingsEndpoint = "/api/search/channels";
const searchChannelNames = Object.freeze({ local_no_api: "360 搜索", deepseek_api: "DeepSeek Search API" });
const searchChannelStates = Object.freeze({ available: "可用", disabled: "已停用", dormant: "待配置 API Key" });
const searchChannelIds = Object.keys(searchChannelNames);
const searchRejectedCodes = new Set(["hub.search.revision_conflict", "hub.search.invalid_request",
  "hub.search.configuration_invalid", "hub.search.configuration_write_failed",
  "hub.search.channel_in_use", "hub.search.channel_unavailable"]);

function searchChannelAvailability(row) {
  return !row.enabled ? "disabled" : row.channel_id === "local_no_api" || row.credential_present ? "available" : "dormant";
}

function validSearchPolicy(limit, timeout) {
  return Number.isInteger(limit) && limit >= 1 && limit <= 10 &&
    Number.isFinite(timeout) && timeout >= 2 && timeout <= 60;
}

function searchChannelsSnapshot(value) {
  if (!value || value.schema_version !== "2.0" || !Number.isSafeInteger(value.revision) || value.revision < 0 ||
    !Array.isArray(value.channels) || value.channels.length !== 2 ||
    !searchChannelIds.includes(value.primary?.beichen) || !searchChannelIds.includes(value.primary?.workbench)) {
    throw new Error("search_snapshot_invalid");
  }
  const channels = searchChannelIds.map(channel_id => {
    const row = value.channels.find(item => item?.channel_id === channel_id);
    if (!row || typeof row.enabled !== "boolean" || typeof row.credential_present !== "boolean" ||
      (channel_id === "local_no_api" && row.credential_present) ||
      !validSearchPolicy(row.default_limit, row.request_timeout_seconds) || row.availability !== searchChannelAvailability(row)) {
      throw new Error("search_snapshot_invalid");
    }
    return { channel_id, enabled: row.enabled, default_limit: row.default_limit, request_timeout_seconds: row.request_timeout_seconds,
      credential_present: row.credential_present, availability: row.availability };
  });
  const primary = { beichen: value.primary.beichen, workbench: value.primary.workbench };
  if (Object.values(primary).some(id => !channels.find(row => row.channel_id === id).enabled)) throw new Error("search_snapshot_invalid");
  return { schema_version: value.schema_version, revision: value.revision, channels, primary };
}

function confirmedSearchMutation(before, mutation, response) {
  const next = searchChannelsSnapshot(response);
  const expected = {
    ...before, revision: before.revision + 1,
    primary: mutation.mutation_kind === "set_primary" ? { ...before.primary, [mutation.consumer]: mutation.channel_id } : before.primary,
    channels: before.channels.map(row => {
      if (row.channel_id !== mutation.channel_id || mutation.mutation_kind === "set_primary") return row;
      const updated = mutation.mutation_kind === "clear_channel_credential" ? { ...row, credential_present: false } : {
        ...row, enabled: mutation.enabled, default_limit: mutation.default_limit,
        request_timeout_seconds: mutation.request_timeout_seconds,
        credential_present: mutation.credential_value !== undefined || row.credential_present,
      };
      return { ...updated, availability: searchChannelAvailability(updated) };
    }),
  };
  if (JSON.stringify(next) !== JSON.stringify(expected)) throw new Error("search_snapshot_invalid");
  return next;
}

function createSearchSettingsView({ isCurrent, dirty, render, update, reset }) {
  const view = { snapshot: null, busy: false, locked: false, notice: "", noticeKind: "" };
  const setNotice = (notice, kind = "") => { view.notice = notice; view.noticeKind = kind; };
  const read = async () => {
    if (view.busy || !isCurrent()) return;
    const retainDraft = dirty(), reconciling = view.locked;
    view.busy = true;
    setNotice("");
    if (view.snapshot) update(); else render();
    try {
      const next = searchChannelsSnapshot(await api(searchSettingsEndpoint));
      if (!isCurrent()) return;
      if (view.snapshot && next.revision < view.snapshot.revision) throw new Error("search_snapshot_invalid");
      if (retainDraft && !reconciling) {
        setNotice(next.revision === view.snapshot.revision ? "" : "搜索设置已变化，未保存的输入已保留。");
        return;
      }
      view.snapshot = next;
      view.locked = false;
      if (!retainDraft) reset();
      setNotice(reconciling ? "已读取当前设置，请核对保留的输入。" : "");
      render();
    } catch {
      if (isCurrent()) setNotice("无法读取搜索设置，当前输入已保留。", "error");
    } finally {
      view.busy = false;
      if (isCurrent()) { if (view.snapshot) update(); else render(); }
    }
  };
  const apply = async (mutation, onConfirmed) => {
    if (view.busy || view.locked || !view.snapshot || !isCurrent()) return;
    view.busy = true;
    setNotice("正在保存");
    update();
    try {
      const next = confirmedSearchMutation(view.snapshot, mutation,
        await api(searchSettingsEndpoint, jsonBody({ expected_revision: view.snapshot.revision, ...mutation })));
      if (!isCurrent()) return;
      view.snapshot = next;
      onConfirmed();
      setNotice(mutation.mutation_kind === "set_primary" ? "主搜索服务已保存" :
        mutation.mutation_kind === "clear_channel_credential" ? "搜索密钥已清除" : "搜索服务连接已保存", "success");
      render();
    } catch (error) {
      if (!isCurrent()) return;
      const code = String(error?.code || error?.message || "").split(":", 1)[0];
      const rejected = searchRejectedCodes.has(code);
      view.locked = !rejected || code === "hub.search.revision_conflict";
      setNotice(code === "hub.search.revision_conflict" ? "搜索设置已变化，请刷新核对。"
        : code === "hub.search.channel_in_use" ? "此连接是当前的主搜索服务，请先在模型设置（星核熔炉）中更换主搜索服务。"
        : code === "hub.search.channel_unavailable" ? "此服务连接当前无法使用，请核对连接配置。"
        : rejected ? "搜索设置未保存，输入已保留。" : "还不能确认是否已保存。请先刷新核对，当前输入已保留，不会自动重复提交。", "error");
    } finally {
      view.busy = false;
      if (isCurrent()) update();
    }
  };
  return { view, read, apply };
}

function paintSearchNotice(message, view) {
  message.textContent = view.notice;
  message.className = "status" + (view.noticeKind ? " " + view.noticeKind : "");
  message.setAttribute("role", view.noticeKind === "error" ? "alert" : "status");
}

async function loadSearchChannels() {
  const viewScope = captureSettingsView();
  const isCurrent = viewScope.isCurrent;
  let channelId = "local_no_api", draft = null, credential = "";
  const currentRow = () => view.snapshot?.channels.find(row => row.channel_id === channelId);
  const inUse = () => view.snapshot && Object.values(view.snapshot.primary).includes(channelId);
  const dirty = () => credential !== "" || !!(draft && (draft.enabled !== currentRow().enabled ||
    Number(draft.limit) !== currentRow().default_limit || Number(draft.timeout) !== currentRow().request_timeout_seconds));
  const reset = () => { draft = null; credential = ""; };
  app.innerHTML = `<div class="pageShell v3ModelPage"><header class="settings-page-actions">
    <div class="v3RefreshToolbar"><button id="searchChannelsRefresh" type="button" class="secondary iconButton settings-icon-button" title="刷新搜索服务" aria-label="刷新搜索服务">${memeIcon("refresh")}</button></div></header>
    <section class="settings-group channelWorkspace" id="searchChannelsBody" aria-label="搜索服务">
      <header class="settings-group-head"><h3>搜索服务</h3></header>
      <div class="settings-group-body"><div id="searchChannelsNotice" class="status" role="status" aria-live="polite"></div>
        <div id="searchChannelsFields"></div></div></section></div>`;
  const body = byId("searchChannelsBody"), fields = byId("searchChannelsFields"), refresh = byId("searchChannelsRefresh");
  const validDraft = () => draft && validSearchPolicy(Number(draft.limit), Number(draft.timeout)) && !/\s/u.test(credential);
  const update = () => {
    refresh.disabled = view.busy;
    body.setAttribute("aria-busy", String(view.busy));
    body.querySelectorAll("input,button").forEach(control => { control.disabled = view.busy || view.locked; });
    const save = byId("searchChannelsSave"), clear = byId("searchChannelsClearKey"), enabled = byId("searchChannelsEnabled");
    if (save) save.disabled = view.busy || view.locked || !dirty() || !validDraft() || (inUse() && !draft.enabled);
    if (clear) clear.disabled = view.busy || view.locked || !currentRow().credential_present;
    if (enabled) enabled.disabled = view.busy || view.locked || inUse();
    paintSearchNotice(byId("searchChannelsNotice"), view);
  };
  const render = () => {
    if (!view.snapshot) {
      fields.innerHTML = `<p class="settings-status">${view.busy ? "正在读取搜索服务" : "当前无法读取搜索设置"}</p>`;
      update();
      return;
    }
    const row = currentRow();
    if (draft === null) draft = { enabled: row.enabled, limit: String(row.default_limit), timeout: String(row.request_timeout_seconds) };
    fields.innerHTML = `<div class="masterDetail">
      <aside class="masterPane"><div class="masterList" aria-label="搜索服务连接列表">
        ${view.snapshot.channels.map(item => `<button type="button" class="selectChannel${item.channel_id === channelId ? " selected" : ""}" data-search-channel="${item.channel_id}"
          aria-pressed="${item.channel_id === channelId}">${searchChannelNames[item.channel_id]}<span>${searchChannelStates[item.availability]}</span></button>`).join("")}
      </div></aside>
      <section class="detailPane" aria-label="${searchChannelNames[channelId]}">
        <header class="settings-group-head"><h3>${searchChannelNames[channelId]}</h3></header>
        <form id="searchChannelsForm">
          <div class="settings-group-body"><div class="settings-field-grid">
            <label class="settings-field"><span><input id="searchChannelsEnabled" type="checkbox" ${draft.enabled ? "checked" : ""}> 启用服务连接</span>
              ${inUse() ? '<small class="muted">当前主搜索服务</small>' : ""}</label>
            <label class="settings-field"><span>默认结果数</span><input id="searchChannelsLimit" type="number" required min="1" max="10" step="1" value="${escapeHtml(draft.limit)}"></label>
            <label class="settings-field"><span>请求超时（秒）</span><input id="searchChannelsTimeout" type="number" required min="2" max="60" step="any" value="${escapeHtml(draft.timeout)}"></label>
            ${channelId === "deepseek_api" ? `<label class="settings-field"><span>DeepSeek API Key</span><input id="searchChannelsKey" type="password" maxlength="8192" autocomplete="off" placeholder="留空保留已保存的密钥"></label>` : ""}
          </div><div class="settings-actions">
            ${channelId === "deepseek_api" ? `<button id="searchChannelsClearKey" type="button" class="secondary">${memeIcon("trash")}清除密钥</button>` : ""}
            <button id="searchChannelsSave" type="submit">${memeIcon("save")}保存服务连接</button>
          </div></div>
        </form>
      </section></div>`;
    fields.querySelectorAll("[data-search-channel]").forEach(button => {
      button.onclick = () => {
        if (view.busy || view.locked || channelId === button.dataset.searchChannel) return;
        if (dirty() && !window.confirm("切换服务连接会放弃未保存的输入，是否继续？")) return;
        reset();
        channelId = button.dataset.searchChannel;
        view.notice = ""; view.noticeKind = "";
        render();
      };
    });
    for (const [id, key] of [["searchChannelsEnabled", "enabled"], ["searchChannelsLimit", "limit"], ["searchChannelsTimeout", "timeout"]]) {
      byId(id).oninput = event => {
        draft[key] = key === "enabled" ? event.currentTarget.checked : event.currentTarget.value;
        update();
      };
    }
    const key = byId("searchChannelsKey");
    if (key) {
      key.value = credential;
      key.oninput = event => { credential = event.currentTarget.value; update(); };
      byId("searchChannelsClearKey").onclick = () => {
        if (!currentRow().credential_present || !window.confirm("确定清除 DeepSeek 搜索密钥吗？")) return;
        return apply({ mutation_kind: "clear_channel_credential", channel_id: "deepseek_api" }, () => { credential = ""; });
      };
    }
    byId("searchChannelsForm").onsubmit = event => {
      event.preventDefault();
      if (!dirty() || !validDraft() || (inUse() && !draft.enabled)) return;
      return apply({ mutation_kind: "update_channel", channel_id: channelId, enabled: draft.enabled,
        default_limit: Number(draft.limit), request_timeout_seconds: Number(draft.timeout),
        ...(key && credential !== "" ? { credential_value: credential } : {}),
      }, reset);
    };
    update();
  };
  const { view, read, apply } = createSearchSettingsView({ isCurrent, dirty, render, update, reset });
  const guard = () => view.busy ? { kind: "block", message: "正在读取或保存搜索设置，请等待结果。" }
    : dirty() || view.locked ? { kind: "confirm", message: "离开会放弃搜索服务连接的草稿，是否继续？" } : null;
  viewScope.onBeforeLeave(guard);
  viewScope.onBeforeHostLeave?.(guard);
  viewScope.onCleanup(reset);
  refresh.onclick = read;
  await read();
}

function mountBeichenPrimarySearch(host, viewScope) {
  let draft = null;
  const isCurrent = () => viewScope.isCurrent() && host.isConnected;
  const dirty = () => draft !== null && draft !== view.snapshot?.primary.beichen;
  const reset = () => { draft = null; };
  host.innerHTML = `<section class="settings-group"><header class="settings-group-head"><h3>主搜索服务</h3>
    <button type="button" class="secondary iconButton settings-icon-button" data-search-refresh title="刷新搜索服务" aria-label="刷新搜索服务">${memeIcon("refresh")}</button>
    </header><div class="settings-group-body"><div class="status" role="status" aria-live="polite" data-search-notice></div><div data-search-fields></div></div></section>`;
  const fields = host.querySelector("[data-search-fields]"), refresh = host.querySelector("[data-search-refresh]");
  const selected = () => view.snapshot?.channels.find(row => row.channel_id === (draft ?? view.snapshot.primary.beichen));
  const update = () => {
    refresh.disabled = view.busy;
    host.setAttribute("aria-busy", String(view.busy));
    const select = fields.querySelector("select"), save = fields.querySelector("button");
    if (select) select.disabled = view.busy || view.locked;
    if (save) save.disabled = view.busy || view.locked || !dirty() || selected()?.availability !== "available";
    paintSearchNotice(host.querySelector("[data-search-notice]"), view);
  };
  const render = () => {
    if (!view.snapshot) {
      fields.innerHTML = `<p class="settings-status">${view.busy ? "正在读取搜索服务" : "当前无法读取搜索设置"}</p>`;
      update();
      return;
    }
    fields.innerHTML = `<form><label class="settings-field"><span>搜索引擎</span><select>
      ${view.snapshot.channels.map(row => `<option value="${row.channel_id}" ${row.availability === "available" ? "" : "disabled"}>
        ${searchChannelNames[row.channel_id]}${row.availability === "available" ? "" : " · " + searchChannelStates[row.availability]}</option>`).join("")}
      </select></label><div class="settings-actions"><button type="submit">${memeIcon("save")}保存主搜索服务</button></div></form>`;
    const select = fields.querySelector("select");
    select.value = selected()?.channel_id ?? "";
    select.onchange = () => { draft = select.value; update(); };
    fields.querySelector("form").onsubmit = event => {
      event.preventDefault();
      if (dirty() && selected()?.availability === "available") {
        return apply({ mutation_kind: "set_primary", consumer: "beichen", channel_id: selected().channel_id }, reset);
      }
    };
    update();
  };
  const { view, read, apply } = createSearchSettingsView({ isCurrent, dirty, render, update, reset });
  const guard = () => !isCurrent() ? null : view.busy ? { kind: "block", message: "正在读取或保存主搜索服务，请等待结果。" }
    : dirty() || view.locked ? { kind: "confirm", message: "离开会放弃主搜索服务的草稿，是否继续？" } : null;
  viewScope.onBeforeLeave(guard);
  viewScope.onBeforeHostLeave?.(guard);
  refresh.onclick = read;
  return read();
}
