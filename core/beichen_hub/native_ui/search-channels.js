function searchChannelsSnapshot(value) {
  if (!value || value.schema_version !== "1.0" ||
    !Number.isSafeInteger(value.revision) || value.revision < 0 ||
    !["local_no_api", "deepseek_api"].includes(value.backend) ||
    !Number.isInteger(value.default_limit) || value.default_limit < 1 || value.default_limit > 10 ||
    !Number.isFinite(value.request_timeout_seconds) || value.request_timeout_seconds < 2 || value.request_timeout_seconds > 60 ||
    typeof value.credential_present !== "boolean" ||
    !["available", "dormant"].includes(value.availability))
    throw new Error("search_snapshot_invalid");
  return {
    schema_version: value.schema_version,
    revision: value.revision,
    backend: value.backend,
    default_limit: value.default_limit,
    request_timeout_seconds: value.request_timeout_seconds,
    credential_present: value.credential_present,
    availability: value.availability,
  };
}

async function loadSearchChannels() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  const endpoint = "/api/search/channels";
  let snapshot = null, draft = null, credential = "", busy = false, reconciliationRequired = false;
  let notice = "", noticeKind = "";
  const policy = value => ({
    backend: value.backend,
    default_limit: value.default_limit,
    request_timeout_seconds: value.request_timeout_seconds,
  });
  const policyDirty = () => draft && snapshot &&
    JSON.stringify(draft) !== JSON.stringify(policy(snapshot));
  const validPolicy = () => draft &&
    Number.isInteger(draft.default_limit) && draft.default_limit >= 1 && draft.default_limit <= 10 &&
    Number.isFinite(draft.request_timeout_seconds) && draft.request_timeout_seconds >= 2 && draft.request_timeout_seconds <= 60;
  const canEditKey = () => draft?.backend === "deepseek_api";
  const credentialDirty = () => canEditKey() && credential.length > 0;
  viewScope.onBeforeLeave(() => busy ? { kind: "block", message: "正在读取或保存搜索设置，请等待结果。" }
    : policyDirty() || credential || reconciliationRequired ? { kind: "confirm", message: "离开将放弃当前搜索设置草稿；未确认的提交仍需回读核对，是否继续？" } : null);
  viewScope.onCleanup(() => { credential = ""; });
  app.innerHTML = `<div class="pageShell v3ModelPage"><header class="pageIntro"><div><h2>搜索渠道</h2></div>
    <div class="v3RefreshToolbar"><button id="searchChannelsRefresh" type="button" class="secondary iconButton" title="刷新搜索渠道" aria-label="刷新搜索渠道">${memeIcon("refresh")}</button></div></header>
    <div id="searchChannelsNotice" class="status" role="status" aria-live="polite"></div>
    <section id="searchChannelsBody" aria-label="北辰搜索设置"></section></div>`;
  const body = byId("searchChannelsBody"), refresh = byId("searchChannelsRefresh");
  const updateControls = () => {
    if (!viewScope.isCurrent()) return;
    refresh.disabled = busy;
    body.setAttribute("aria-busy", String(busy));
    body.querySelectorAll("input,button").forEach(control => { control.disabled = busy; });
    const save = byId("searchChannelsSave"), clearKey = byId("searchChannelsClearKey");
    if (save) save.disabled = busy || reconciliationRequired || (!policyDirty() && !credentialDirty()) || !validPolicy();
    if (clearKey) clearKey.disabled = busy || reconciliationRequired || !canEditKey() || snapshot.backend !== "deepseek_api" || !snapshot.credential_present;
    const message = byId("searchChannelsNotice");
    message.textContent = notice;
    message.className = "status" + (noticeKind ? " " + noticeKind : "");
    message.setAttribute("role", noticeKind === "error" ? "alert" : "status");
  };
  const render = () => {
    if (!viewScope.isCurrent()) return;
    if (!snapshot || !draft) {
      body.innerHTML = busy ? '<p class="muted" role="status">正在读取搜索渠道</p>' : "";
      updateControls();
      return;
    }
    const pending = snapshot.backend !== draft.backend;
    const available = !pending && (snapshot.backend === "local_no_api" || snapshot.credential_present) && snapshot.availability === "available";
    const state = reconciliationRequired ? "设置待核对" : pending ? "渠道待保存" : available ? "可用" : "待配置 API Key";
    body.innerHTML = `<div class="formActions"><span class="status">设置版本 r${escapeHtml(snapshot.revision)}</span><span class="statusPill ${available ? "good" : "warn"}">${state}</span></div>
      <fieldset style="border:0;padding:0;margin:20px 0"><legend>搜索渠道</legend><div class="toggleGrid">
        <label class="toggleOption"><input type="radio" name="hub-search-backend" value="local_no_api" ${draft.backend === "local_no_api" ? "checked" : ""}><span>360 搜索<small class="muted"> · 免 API Key，默认渠道</small></span></label>
        <label class="toggleOption"><input type="radio" name="hub-search-backend" value="deepseek_api" ${draft.backend === "deepseek_api" ? "checked" : ""}><span>DeepSeek Search API<small class="muted"> · 使用自己的 API Key</small></span></label>
      </div></fieldset>
      <div class="fieldGrid"><label class="field"><span>默认结果数</span><input id="searchChannelsLimit" type="number" min="1" max="10" step="1" value="${escapeHtml(draft.default_limit)}"></label>
        <label class="field"><span>请求超时（秒）</span><input id="searchChannelsTimeout" type="number" min="2" max="60" step="any" value="${escapeHtml(draft.request_timeout_seconds)}"></label></div>
      ${!canEditKey() ? "" : `<div style="margin-top:24px"><label class="field"><span>北辰 DeepSeek API Key</span><input id="searchChannelsKey" type="password" autocomplete="off" placeholder="留空保留已保存的密钥"><small class="muted">留空保留已保存的密钥；尚未配置时需填写</small></label>
        <div class="formActions" style="margin-top:12px"><button id="searchChannelsClearKey" type="button" class="secondary">${memeIcon("trash")}清除凭据</button></div></div>`}
      <div class="formActions" style="margin-top:16px"><button id="searchChannelsSave" type="button">${memeIcon("save")}保存搜索设置</button></div>`;
    body.querySelectorAll('input[name="hub-search-backend"]').forEach(control => {
      control.onchange = () => {
        if (busy) return;
        draft.backend = control.value;
        if (!reconciliationRequired) { notice = ""; noticeKind = ""; }
        render();
      };
    });
    for (const [id, field] of [["searchChannelsLimit", "default_limit"], ["searchChannelsTimeout", "request_timeout_seconds"]]) {
      byId(id).oninput = event => {
        if (busy) return;
        draft[field] = Number(event.currentTarget.value);
        updateControls();
      };
    }
    byId("searchChannelsSave").onclick = () => mutate();
    const key = byId("searchChannelsKey");
    if (key) {
      key.value = credential;
      key.oninput = event => {
        if (busy) return;
        credential = event.currentTarget.value;
        updateControls();
      };
      byId("searchChannelsClearKey").onclick = () => {
        if (busy || reconciliationRequired || !canEditKey() || snapshot.backend !== "deepseek_api" || !snapshot.credential_present || !window.confirm("确定清除北辰搜索凭据吗？")) return;
        return mutate(true);
      };
    }
    updateControls();
  };
  const errorNotice = error => {
    const code = String(error?.code || error?.message || "");
    return code === "hub.search.revision_conflict" || code.startsWith("hub.search.revision_conflict:")
      ? "搜索设置已变化，请刷新后核对并重试。"
      : "搜索设置操作失败，请重试。";
  };
  const errorCode = error => String(error?.code || error?.message || "").split(":", 1)[0];
  const rejected = error => ["hub.search.revision_conflict", "hub.search.invalid_request", "hub.search.configuration_invalid", "hub.search.configuration_write_failed"].includes(errorCode(error));
  const mutate = async (clear = false) => {
    if (busy || reconciliationRequired || !snapshot || !draft || (!clear && (!validPolicy() || (!policyDirty() && !credentialDirty())))) return;
    const submitted = { ...draft }, submittedCredential = canEditKey() ? credential : "";
    if (!clear && submittedCredential.length > 0 && !submittedCredential.trim()) {
      notice = "API Key 不能只包含空白字符。";
      noticeKind = "error";
      updateControls();
      return;
    }
    busy = true;
    notice = "正在保存";
    noticeKind = "";
    updateControls();
    let confirmed = snapshot, policySaved = false, stage = clear || !policyDirty() ? "credential" : "policy";
    const applyMutation = async mutation => {
      const next = searchChannelsSnapshot(await api(endpoint, jsonBody({ expected_revision: confirmed.revision, ...mutation })));
      if (!viewScope.isCurrent()) return false;
      const expectedPolicy = mutation.mutation_kind === "replace_policy" ? submitted : policy(confirmed);
      const matches = Object.entries(policy(next)).every(([field, value]) => expectedPolicy[field] === value) &&
        (mutation.mutation_kind === "replace_policy" || next.credential_present === (mutation.mutation_kind === "set_credential"));
      if (next.revision <= confirmed.revision || !matches) throw new Error("search_snapshot_invalid");
      confirmed = next;
      return true;
    };
    try {
      if (clear) {
        if (!await applyMutation({ mutation_kind: "clear_credential" })) return;
      } else {
        if (policyDirty()) {
          if (!await applyMutation({ mutation_kind: "replace_policy", ...submitted })) return;
          policySaved = true;
        }
        if (submittedCredential) {
          stage = "credential";
          if (!await applyMutation({ mutation_kind: "set_credential", credential_value: submittedCredential })) return;
        }
      }
      snapshot = confirmed;
      if (!clear) draft = policy(confirmed);
      if (clear || submittedCredential) credential = "";
      const missingKey = !clear && confirmed.backend === "deepseek_api" && !confirmed.credential_present;
      notice = missingKey ? "搜索设置已保存，但尚未配置 API Key；请输入后再保存。" : clear ? "搜索凭据已清除" : "搜索设置已保存";
      noticeKind = missingKey ? "error" : "success";
      render();
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      snapshot = confirmed;
      const uncertain = !rejected(error);
      reconciliationRequired = uncertain || errorCode(error) === "hub.search.revision_conflict";
      const partial = policySaved && stage === "credential";
      notice = uncertain
        ? `${partial ? "搜索设置已保存，但凭据提交结果尚未确认。" : "提交结果尚未确认。"}请刷新核对；当前输入已保留，不会自动重提。`
        : `${partial ? "搜索设置已保存，但凭据未保存。" : ""}${errorNotice(error)}`;
      noticeKind = "error";
      render();
    } finally {
      busy = false;
      updateControls();
    }
  };
  const read = async () => {
    if (busy) return;
    const retainDraft = policyDirty() || credential.length > 0;
    const reconciling = reconciliationRequired;
    busy = true;
    notice = "正在读取搜索渠道";
    noticeKind = "";
    if (!snapshot) render();
    else updateControls();
    try {
      const next = searchChannelsSnapshot(await api(endpoint));
      if (!viewScope.isCurrent()) return;
      if (retainDraft && !reconciling) {
        notice = "刷新没有替换未保存的搜索设置或密钥。保存时仍会校验原设置版本。";
        return;
      }
      snapshot = next;
      reconciliationRequired = false;
      if (!retainDraft) draft = policy(snapshot);
      notice = reconciling ? "已读取当前设置，请核对保留的输入后再保存。" : "";
      render();
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      notice = errorNotice(error);
      noticeKind = "error";
      if (!snapshot) body.replaceChildren();
    } finally {
      busy = false;
      updateControls();
    }
  };
  refresh.onclick = read;
  await read();
}
