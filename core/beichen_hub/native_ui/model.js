function openAIReasoningOptions(model) {
  const family = model.trim().replace(/-\d{4}-\d{2}-\d{2}$/, "");
  if (["gpt-6-astra", "gpt-6.1-sol"].includes(family)) return ["low", "medium", "high", "xhigh", "max"];
  if (["gpt-6.1-terra", "gpt-6-sol", "gpt-6-luna"].includes(family)) return ["none", "low", "medium", "high", "xhigh", "max"];
  return ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
}
function readOpenAIReasoning(text) {
  try {
    const object = value => value !== null && typeof value === "object" && !Array.isArray(value);
    const parameters = JSON.parse(text || "{}");
    if (!object(parameters) || (parameters.reasoning !== undefined && !object(parameters.reasoning))) {
      throw new Error("请检查模型高级参数中的 reasoning 对象。");
    }
    const nested = parameters.reasoning?.effort, legacy = parameters.reasoning_effort;
    if (nested !== undefined && legacy !== undefined && nested !== legacy) {
      throw new Error("两处推理强度设置不一致，请检查模型高级参数。");
    }
    const effort = nested !== undefined ? nested : legacy;
    if (effort !== undefined && (typeof effort !== "string" || !effort)) throw new Error("推理强度必须是有效的档位名称。");
    return { parameters, enabled: effort !== undefined, effort: effort ?? "medium", error: "" };
  } catch (error) {
    return { parameters: null, enabled: false, effort: "medium", error: error instanceof SyntaxError
      ? "请先修正模型高级参数中的 JSON。" : error.message };
  }
}
function writeOpenAIReasoning(text, enabled, effort) {
  const state = readOpenAIReasoning(text);
  if (state.parameters === null) throw new Error(state.error);
  const parameters = { ...state.parameters }, reasoning = { ...parameters.reasoning };
  delete parameters.reasoning_effort; delete reasoning.effort;
  if (enabled) reasoning.effort = effort;
  if (Object.keys(reasoning).length) parameters.reasoning = reasoning;
  else delete parameters.reasoning;
  return JSON.stringify(parameters, null, 2);
}

function personalityModelSaveRevision(model, previous = {}) {
  const revision = model.revision;
  const writable =
    (model.status === "ready" && revision >= 1) ||
    (model.status === "unavailable" &&
      model.failure_reason === "route_unavailable" &&
      revision >= 1) ||
    (model.status === "missing" &&
      model.failure_reason === "file_missing" &&
      revision === 0);
  if (
    !writable ||
    !Number.isSafeInteger(revision) ||
    !Number.isSafeInteger(model.user_max_concurrency) ||
    model.user_max_concurrency < 1
  )
    throw new Error("当前人格模型缺少可用 revision 或并发投影，不能安全保存");
  // A bootstrap projection is not an edited, revisioned configuration.
  if (
    (previous.status === "ready" ||
      (previous.status === "unavailable" &&
        previous.failure_reason === "route_unavailable")) &&
    Number.isSafeInteger(previous.revision) &&
    previous.revision >= 1 &&
    previous.revision !== revision
  )
    throw new Error("人格模型设置已变化，已刷新状态；请核对当前选择后重试");
  return revision;
}

function isBuiltInVitsChannel(channel) {
  return channel?.provider_id === "local" &&
    ["local_speech", "local_placeholder"].includes(channel.adapter) &&
    channel.channel_role === "tts" && channel.models?.length === 1 &&
    channel.models[0].model_id === "vits_aishell3_zh_int8" &&
    channel.models[0].operations?.includes("text_to_speech");
}

function registeredOcrRows(value) {
  const rows = value?.ocr_channels;
  if (!Array.isArray(rows) || rows.some(row => row?.channel?.channel_role !== "ocr" ||
    row.channel.system_managed !== true || !Array.isArray(row.channel.models) || typeof row.routable !== "boolean")) return null;
  return rows;
}

function renderOcrChannels(rows) {
  const body = rows === null ? '<p class="settings-status" role="status">还不能确认文字识别服务的登记状态。</p>'
    : rows.length === 0 ? '<p class="settings-status" role="status">尚未登记文字识别服务。</p>'
      : `<div class="settings-table-scroll"><table aria-label="文字识别服务（OCR）">
        <thead><tr><th scope="col">本机模型</th><th scope="col">设备</th><th scope="col">模型校验</th><th scope="col">状态</th></tr></thead>
        <tbody>${rows.map(({ channel, routable, unavailable_reason: reason }) => `<tr>
          <td>${escapeHtml(channel.models.map(model => model.provider_model).join("、") || "未登记模型")}</td>
          <td>${escapeHtml(typeof channel.options?.device === "string" ? channel.options.device : "未读取")}</td>
          <td>${channel.options?.model_presence === "verified" ? "已校验" : "未校验"}</td>
          <td>${reason === "deployment-deferred" ? "暂不部署" : routable ? "可用" : "当前不可用"}</td>
        </tr>`).join("")}</tbody></table></div>`;
  return `<section class="settings-group"><header class="settings-group-head"><h3>文字识别服务（OCR）</h3></header>
    <div class="settings-group-body">${body}</div></section>`;
}

async function mountOcrDefault(host, scope, markDirty, markSaving) {
  const endpoint = "/api/llm/ocr/settings";
  host.innerHTML = `<p class="settings-status" role="status">正在读取文字识别模型</p>`;
  const paint = (snapshot, status = "") => {
    if (!scope.isCurrent() || !host.isConnected) return;
    const rows = registeredOcrRows(snapshot);
    const current = snapshot?.default_model_id;
    if (rows === null || typeof current !== "string") {
      host.innerHTML = '<p class="settings-status" role="alert">无法读取文字识别模型，请刷新。</p>';
      return;
    }
    const options = rows.flatMap(({ channel, routable }) => channel.models.map(model => ({ ...model, routable })));
    host.innerHTML = `<div class="settings-field-grid"><label class="settings-field"><span>文字识别模型（OCR）</span>
      <select data-ocr-model>${options.map(model => `<option value="${escapeHtml(model.model_id)}" ${model.model_id === current ? "selected" : ""} ${model.routable ? "" : "disabled"}>${escapeHtml(model.provider_model)}${model.routable ? "" : "（当前不可用）"}</option>`).join("")}</select>
      </label></div><div class="settings-actions"><button data-ocr-save type="button" disabled>${memeIcon("save")}保存文字识别模型</button>
      <div class="status" role="status">${escapeHtml(status)}</div></div>`;
    const select = host.querySelector("[data-ocr-model]"), save = host.querySelector("[data-ocr-save]");
    const notice = host.querySelector("[role=status]");
    select.onchange = () => {
      markDirty(select.value !== current);
      save.disabled = select.value === current;
      notice.textContent = "";
    };
    save.onclick = async () => {
      if (save.disabled) return;
      const modelId = select.value;
      markSaving(true);
      select.disabled = save.disabled = true;
      notice.textContent = "正在保存";
      try {
        const next = await api(endpoint, jsonBody({ model_id: modelId }));
        if (next?.default_model_id !== modelId) throw new Error("ocr_default_not_confirmed");
        markDirty(false);
        paint(next, "文字识别模型已保存");
      } catch {
        notice.textContent = "还不能确认文字识别模型是否已保存。请先刷新核对，再决定是否重试。";
        select.disabled = save.disabled = false;
      } finally {
        markSaving(false);
      }
    };
  };
  try { paint(await api(endpoint)); }
  catch { paint(null); }
}

async function loadForgeChannels() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  const settingsEndpoint = "/api/settings";
  const v3ModelMode =
    /^model-(home|chat|vision|stt|tts|embedding|rerank|image_generation|video_generation|ocr)$/.test(v3View);
  let activeTab = v3ModelMode ? v3View.slice("model-".length) : "chat";
  const readsRoleSettings = !v3ModelMode || activeTab === "home";
  let [value, settings, runtimeSettings] = await Promise.all([
    typeof readSiblingSettings === "function" ? readSiblingSettings("/api/llm/channels") : api("/api/llm/channels"),
    readsRoleSettings ? api(settingsEndpoint) : {},
    activeTab === "home" ? api("/api/module01/settings") : {},
  ]);
  if (!viewScope.isCurrent()) return;
  const channelSurfaceName = "模型服务";
  let pageDirty = false, saving = false, ocrDirty = false, ocrSaving = false;
  const leaveWarning = () => saving || ocrSaving ? { kind: "block", message: "正在保存并核对设置，请等待结果后再切换页面。" }
    : channelEditor.dirty || pageDirty || ocrDirty ? { kind: "confirm", message: "离开将放弃当前未保存的设置，是否继续？" } : null;
  const bindOcrDefault = () => mountOcrDefault(byId("beichenOcrDefault"), viewScope,
    dirty => { ocrDirty = dirty; }, pending => { ocrSaving = pending; });
  viewScope.onBeforeLeave(leaveWarning);
  const routeUsable = (route) => route.credential_ready !== false && route.selectable !== false;
  const routeOption = (route, selected) => {
    const usable = routeUsable(route);
    const suffix = !usable
      ? route.credential_ready === false ? " - API Key 未配置" : " - 当前不可用"
      : "";
    const localVits = value.channels?.find(channel =>
      channel.channel_id === route.channel_id && isBuiltInVitsChannel(channel));
    return `<option value="${escapeHtml(routeValue(route))}" ${usable ? "" : "disabled"} ${
      routeValue(route) === selected ? "selected" : ""
    }>${escapeHtml((localVits ? "vits_aishell3_zh_int8" : route.channel_id === "gpt_sovits_minimal" ? "GPT-SoVITS Minimal Native" : routeLabel(route)) + suffix)}</option>`;
  };
  const roleRoutes = (role) => (settings.role_routes || {})[role] || [];
  const eligibleRoleRoutes = (role) => roleRoutes(role).filter(routeUsable);
  const roleOptionHtml = (role, allowBlank = false) => {
    const current = (settings.roles || {})[role] || null;
    const selected = current ? routeValue(current) : "";
    const blank = allowBlank ? '<option value="">不指定模型</option>' : "";
    return (
      blank +
      roleRoutes(role)
        .map((route) => routeOption(route, selected))
        .join("")
    );
  };
  const rolePages = {
    ...(v3ModelMode ? { home: { label: "模型概览" } } : {}),
    chat: { label: "对话服务" }, vision: { label: "图像理解服务" },
    tts: { label: "语音合成服务" }, stt: { label: "语音识别服务" },
    embedding: { label: "向量化服务（Embedding）" }, rerank: { label: "搜索结果重排服务（Rerank）" },
    image_generation: { label: "图像生成服务" }, video_generation: { label: "视频生成服务" },
    ocr: { label: "文字识别服务（OCR）" },
  };
  const roleOperationMap = {
    chat: "chat",
    vision: "image_understanding",
    tts: "text_to_speech",
    stt: "speech_to_text",
    embedding: "embedding",
    rerank: "rerank",
    image_generation: "image_generation",
    video_generation: "video_generation",
  };
  const switchableRoles = new Set(["vision", "tts", "stt"]);
  const bindingFrom = (id, enabled = true) => {
    const raw = byId(id).value;
    if (!raw) return null;
    const [channel_id, model_id] = parseRouteValue(raw);
    return { enabled, channel_id, model_id };
  };
  const visionProblemText = () => {
    if (settings.vision_binding_problem === "binding_unavailable")
      return "视觉转述已开启，但模型绑定失效；原图不会改发给对话模型。请重新选择视觉模型，或取消勾选并保存。";
    if (settings.vision_binding_problem === "settings_unreadable")
      return "无法读取模型角色配置，不能确认视觉转述已关闭。请先检查并恢复配置。";
    return "";
  };
  const visionFields = (suffix) => {
    const role = settings.roles?.vision;
    const problem = visionProblemText();
    const checked = role?.enabled || settings.vision_binding_problem === "binding_unavailable";
    const disabled = settings.vision_binding_problem === "settings_unreadable" ? "disabled" : "";
    return `<label class="settings-field"><span><input id="visionRoleEnabled${suffix}" type="checkbox" ${checked ? "checked" : ""} ${disabled}> 启用视觉转述</span><select id="roleVision${suffix}" ${disabled}>${roleOptionHtml("vision", true)}</select>
      <small role="status" id="visionBindingNotice${suffix}" ${problem ? "" : "hidden"}>${escapeHtml(problem)}</small></label>
      <label class="settings-field"><span>视觉转述提示词</span><input id="roleVisionPrompt${suffix}" maxlength="2000" ${disabled}
        value="${escapeHtml(role?.caption_prompt || "")}" placeholder="请直接简短描述这张图片"></label>`;
  };
  const visionBindingFrom = suffix => {
    if (settings.vision_binding_problem === "settings_unreadable") throw new Error(visionProblemText());
    const enabled = byId("visionRoleEnabled" + suffix).checked;
    const binding = bindingFrom("roleVision" + suffix, enabled);
    if (enabled && !binding) throw new Error("请选择视觉转述模型，或取消勾选后保存。");
    const prompt = byId("roleVisionPrompt" + suffix).value.trim();
    if (binding && prompt) binding.caption_prompt = prompt;
    return binding;
  };
  const roleChannels = () =>
    activeTab === "home"
      ? []
      : value.channels.filter((channel) => channel.channel_role === activeTab);
  const generationOnly = () => activeTab === "image_generation" || activeTab === "video_generation";

  const render = () => {
    if (!viewScope.isCurrent()) return;
    const pageDefinition = rolePages[activeTab] || {
      label: channelSurfaceName,
    };
    app.innerHTML = `<div class="pageShell${v3ModelMode ? " v3ModelPage" : ""}"><header class="${v3ModelMode ? "settings-page-actions" : "pageIntro"}">${v3ModelMode ? "" : `<h2>${escapeHtml(pageDefinition.label)}</h2>`}
      <span id="routeState" class="statusPill"></span></header>
      <div class="configLayout">${v3ModelMode ? "" : `<aside class="configNav"><header><strong>模型与服务连接</strong></header>
        ${Object.entries(rolePages)
          .map(
            ([key, page]) => `
          <button class="${activeTab === key ? "active" : ""}" data-tab="${key}" type="button">${escapeHtml(page.label)}</button>`,
          )
          .join("")}
        </aside>`}
        <div class="configBody"><section class="configSection" id="rolePage"></section></div></div>
      <div id="channelModalHost"></div></div>`;
    document.querySelectorAll(".configNav button[data-tab]").forEach(
      (button) =>
        (button.onclick = () => {
          if (v3ModelMode) {
            goV3("model-" + button.dataset.tab);
            return;
          }
          if (!channelEditor.resetSelection()) return;
          activeTab = button.dataset.tab;
          render();
        }),
    );
    renderRolePage();
    const routeState = byId("routeState");
    const roles = settings.roles || {};
    const configuredPrimary = roles.primary_chat || null;
    const current = configuredPrimary ? routeValue(configuredPrimary) : "";
    const runnableSelected = !!settings.selected;
    const hasEligible = eligibleRoleRoutes("primary_chat").length > 0;
    const ocr = activeTab === "ocr" ? registeredOcrRows(value) : null;
    routeState.textContent = activeTab === "ocr" ? (ocr === null ? "还不能确认文字识别服务的登记状态" : `已登记 ${ocr.length} 个服务连接`)
      : activeTab !== "home" ? `已配置 ${roleChannels().length} 个服务连接` : runnableSelected
      ? "当前模型可用"
      : current
        ? "已配置，当前模型尚不可用"
        : hasEligible
          ? "请选择默认模型"
          : "没有已配置 API Key 的对话模型";
    routeState.className = "statusPill" + (activeTab !== "home" ? "" : runnableSelected ? " good" : " warn");
    if (v3ModelMode) {
      ensureV3RefreshToolbar();
      mountV3PageFrame();
    }
  };
  const roleBindingFields = (roles) => {
    if (activeTab === "chat") {
      return `<label class="settings-field"><span>北辰中枢（AI）对话模型</span><select id="rolePrimary">${roleOptionHtml("primary_chat")}</select></label>`;
    }
    if (activeTab === "vision") {
      return visionFields("");
    }
    if (activeTab === "tts") {
      return `<label class="settings-field"><span><input id="ttsRoleEnabled" type="checkbox" ${roles.tts?.enabled === true ? "checked" : ""}> 启用 TTS</span><select id="roleTts">${roleOptionHtml("tts")}</select></label>
        <p class="muted" style="grid-column:1/-1">每个语音合成服务连接可单独设置默认音色。请填写对应服务文档中的音色名。</p>`;
    }
    if (activeTab === "stt") {
      return `<label class="settings-field"><span><input id="sttRoleEnabled" type="checkbox" ${roles.stt?.enabled === true ? "checked" : ""}> 启用 STT</span><select id="roleStt">${roleOptionHtml("stt")}</select></label>`;
    }
    if (activeTab === "embedding") {
      return `<label class="settings-field"><span>向量模型（Embedding）</span><select id="roleEmbedding">${roleOptionHtml("embedding", true)}</select></label>`;
    }
    return `<label class="settings-field"><span>重排模型（Rerank）</span><select id="roleRerank">${roleOptionHtml("rerank", true)}</select></label>`;
  };
  const modelBindingFrom = (id, enabled = true, required = false) => {
    const raw = byId(id).value;
    if (!raw) {
      if (required) throw new Error("请为北辰中枢（AI）选择一个可用的对话模型");
      return null;
    }
    const [channel_id, model_id] = parseRouteValue(raw);
    return { enabled, channel_id, model_id };
  };
  const comparableBinding = (value) => {
    if (!value) return null;
    return {
      enabled: value.enabled !== false,
      channel_id: String(value.channel_id || ""),
      model_id: String(value.model_id || ""),
      ...(Object.prototype.hasOwnProperty.call(value, "caption_prompt")
        ? { caption_prompt: value.caption_prompt || null }
        : {}),
    };
  };
  const sameBinding = (expected, actual) =>
    JSON.stringify(comparableBinding(expected)) ===
    JSON.stringify(comparableBinding(actual));
  const roleSummary = (role) => {
    if (role === "primary_chat") {
      const current = runtimeSettings.personality_model?.binding;
      if (!current) return "未绑定";
      return `${current.channel_id || "未知连接"} / ${current.model_id || "未知模型"} · ${runtimeSettings.personality_model?.status || "暂未收到状态"}`;
    }
    const current = (settings.roles || {})[role];
    if (role === "vision" && settings.vision_binding_problem)
      return settings.vision_binding_problem === "binding_unavailable" ? "已启用，模型绑定失效" : "无法读取角色配置";
    if (!current) return "未绑定";
    const state = current.enabled === false ? "已停用" : "已绑定";
    return `${current.channel_id || "未知连接"} / ${current.model_id || "未知模型"} · ${state}`;
  };
  const renderModelHome = (roles) => {
    const box = byId("rolePage");
    box.className = "v3ModelHome";
    box.innerHTML = `<section class="settings-group"><header class="settings-group-head"><div><h3>北辰中枢（AI）对话模型</h3>
        <p>这里只设定北辰中枢（AI）使用的对话模型，不更改对话工作台的默认模型。</p></div></header>
        <div class="settings-group-body"><div class="settings-field-grid"><label class="settings-field"><span>选择模型</span><select id="rolePrimaryHome">${roleOptionHtml("primary_chat")}</select></label>
          <div class="settings-field"><span>同时运行的任务上限</span><strong>${escapeHtml(runtimeSettings.personality_model?.effective_concurrency ?? 1)}</strong><small>该 AI 目前一次只能运行一个任务，暂不支持调整。</small></div></div>
        <div class="settings-actions"><button id="savePrimaryModel" type="button">保存对话模型</button><div id="primaryModelAction" class="status"></div></div></div>
      </section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>专用模型与角色控制</h3>
        <p>视觉、语音、向量和重排模型。</p></div></header>
        <div class="settings-group-body"><div class="v3ModelHomeGrid">
          ${visionFields("Home")}
          <label class="settings-field"><span><input id="sttRoleEnabledHome" type="checkbox" ${roles.stt?.enabled === true ? "checked" : ""}> 启用语音识别</span><select id="roleSttHome">${roleOptionHtml("stt", true)}</select></label>
          <label class="settings-field"><span><input id="ttsRoleEnabledHome" type="checkbox" ${roles.tts?.enabled === true ? "checked" : ""}> 启用语音合成</span><select id="roleTtsHome">${roleOptionHtml("tts", true)}</select></label>
          <label class="settings-field"><span>向量模型（Embedding）</span><select id="roleEmbeddingHome">${roleOptionHtml("embedding", true)}</select></label>
          <label class="settings-field"><span>重排模型（Rerank）</span><select id="roleRerankHome">${roleOptionHtml("rerank", true)}</select></label>
        </div>
        <div class="settings-actions"><button id="saveSpecialistModels" type="button">保存专用模型与角色控制</button><div id="specialistModelAction" class="status"></div></div></div>
      </section>
    <section class="settings-group"><header class="settings-group-head"><div><h3>生效状态</h3></div></header>
        <div class="settings-group-body"><div id="modelHomeSummary" class="summaryGrid">
          ${[
            ["primary_chat", "北辰中枢（AI）对话"],
            ["vision", "视觉"],
            ["stt", "语音识别"],
            ["tts", "语音合成"],
            ["embedding", "向量"],
            ["rerank", "重排"],
          ]
            .map(
              ([role, label]) =>
                `<div class="summaryItem"><span>${escapeHtml(label)}</span><strong>${escapeHtml(roleSummary(role))}</strong></div>`,
            )
            .join("")}
        </div></div></section>
      <section class="settings-group"><header class="settings-group-head"><h3>文字识别（OCR）</h3></header>
        <div class="settings-group-body" id="beichenOcrDefault"></div></section>
      <div id="beichenPrimarySearch"></div>
      <section class="v3ReadonlyBlock"><strong>语音收发</strong><span>QQ 语音回复设置位于“消息回复规则”。</span></section>`;
    const dirtyGroups = new Set();
    const visionControls = () => JSON.stringify([byId("visionRoleEnabledHome").checked,
      byId("roleVisionHome").value, byId("roleVisionPromptHome").value]);
    let savedVisionControls = visionControls();
    byId("visionRoleEnabledHome").indeterminate = settings.vision_binding_problem === "settings_unreadable";
    const updateHomeReadback = group => {
      dirtyGroups.delete(group); pageDirty = dirtyGroups.size > 0;
      if (group === "specialist" || visionControls() === savedVisionControls) {
        const role = settings.roles?.vision;
        byId("visionRoleEnabledHome").checked = !!role?.enabled || settings.vision_binding_problem === "binding_unavailable";
        byId("visionRoleEnabledHome").indeterminate = settings.vision_binding_problem === "settings_unreadable";
        byId("roleVisionHome").innerHTML = roleOptionHtml("vision", true);
        byId("roleVisionPromptHome").value = role?.caption_prompt || "";
        savedVisionControls = visionControls();
      }
      const notice = byId("visionBindingNoticeHome");
      notice.textContent = visionProblemText();
      notice.hidden = !notice.textContent;
      byId("modelHomeSummary").innerHTML = [["primary_chat", "北辰中枢（AI）对话"], ["vision", "视觉"], ["stt", "语音识别"], ["tts", "语音合成"], ["embedding", "向量"], ["rerank", "重排"]]
        .map(([role, label]) => `<div class="summaryItem"><span>${label}</span><strong>${escapeHtml(roleSummary(role))}</strong></div>`).join("");
    };
    const lockHomeControls = () => {
      const controls = [...box.querySelectorAll("input,select,button")]
        .filter(input => !input.closest("#beichenPrimarySearch, #beichenOcrDefault"))
        .map(input => [input, input.disabled]);
      controls.forEach(([input]) => { input.disabled = true; });
      return () => controls.forEach(([input, disabled]) => {
        if (input.isConnected) input.disabled = ["visionRoleEnabledHome", "roleVisionHome", "roleVisionPromptHome"].includes(input.id)
          ? settings.vision_binding_problem === "settings_unreadable" : disabled;
      });
    };
    box.querySelectorAll("input,select").forEach(control => control.addEventListener?.("input", () => {
      dirtyGroups.add(control.id === "rolePrimaryHome" ? "primary" : "specialist"); pageDirty = true;
    }));
    void mountBeichenPrimarySearch(byId("beichenPrimarySearch"), viewScope);
    void bindOcrDefault();
    byId("savePrimaryModel").onclick = async () => {
      if (saving || !viewScope.isCurrent()) return;
      const button = byId("savePrimaryModel"),
        state = byId("primaryModelAction");
      let submitted = false;
      let unlock = () => {};
      try {
        const primary = modelBindingFrom("rolePrimaryHome", true, true);
        const previous = runtimeSettings.personality_model || {};
        button.disabled = true;
        saving = true;
        unlock = lockHomeControls();
        state.textContent = "正在读取对话模型的最新状态…";
        runtimeSettings = await api("/api/module01/settings");
        const runtime = runtimeSettings.personality_model || {};
        const expected_revision = personalityModelSaveRevision(runtime, previous);
        const user_max_concurrency = runtime.user_max_concurrency;
        state.textContent = "正在切换并核对对话模型…";
        const requestPayload = {
          action: "update_personality_runtime",
          expected_revision,
          personality_model: {
            channel_id: primary.channel_id,
            model_id: primary.model_id,
            user_max_concurrency,
          },
        };
        const saved = await api(
          "/api/module01/settings",
          jsonBody(requestPayload),
        );
        submitted = true;
        const confirmed = await api("/api/module01/settings");
        const savedBinding = saved.settings?.personality_model?.binding;
        const confirmedBinding = confirmed.personality_model?.binding;
        if (
          !sameBinding(primary, savedBinding) ||
          !sameBinding(primary, confirmedBinding)
        )
          throw new Error("回读的对话模型与提交的设置不一致");
        runtimeSettings = confirmed;
        settings = await api(settingsEndpoint);
        value = await api("/api/llm/channels");
        if (!viewScope.isCurrent()) return;
        updateHomeReadback("primary");
        const fresh = byId("primaryModelAction");
        if (fresh) fresh.textContent = "北辰中枢（AI）的对话模型已保存，并已重新读取确认";
      } catch (error) {
        if (!viewScope.isCurrent()) return;
        const current = byId("primaryModelAction") || state;
        current.textContent =
          (submitted ? "设置已提交，但未能确认最新状态：" : "保存失败：") +
          (error.message || String(error)) +
          "；当前输入仍保留。";
        current.className = "status bad";
      } finally {
        saving = false;
        unlock();
        if (viewScope.isCurrent() && byId("savePrimaryModel")) byId("savePrimaryModel").disabled = false;
      }
    };
    byId("saveSpecialistModels").onclick = async () => {
      if (saving || !viewScope.isCurrent()) return;
      const button = byId("saveSpecialistModels"),
        state = byId("specialistModelAction");
      let submitted = false;
      let unlock = () => {};
      try {
        const rolesPayload = {
          stt: modelBindingFrom(
            "roleSttHome",
            byId("sttRoleEnabledHome").checked,
          ),
          tts: modelBindingFrom(
            "roleTtsHome",
            byId("ttsRoleEnabledHome").checked,
          ),
          embedding: modelBindingFrom("roleEmbeddingHome"),
          rerank: modelBindingFrom("roleRerankHome"),
        };
        if (settings.vision_binding_problem === "settings_unreadable") throw new Error(visionProblemText());
        if (visionControls() !== savedVisionControls) rolesPayload.vision = visionBindingFrom("Home");
        button.disabled = true;
        saving = true;
        unlock = lockHomeControls();
        state.textContent = "正在保存专用模型并核对...";
        const saved = await api(
          settingsEndpoint,
          jsonBody({ roles: rolesPayload }),
        );
        submitted = true;
        const confirmed = await api(settingsEndpoint);
        for (const [role, expected] of Object.entries(rolesPayload)) {
          if (
            (role === "vision" && (saved.vision_binding_problem || confirmed.vision_binding_problem)) ||
            !sameBinding(expected, (saved.roles || {})[role]) ||
            !sameBinding(expected, (confirmed.roles || {})[role])
          )
            throw new Error("保存校验失败：" + role + " 未回读为提交的绑定");
        }
        settings = confirmed;
        runtimeSettings = await api("/api/module01/settings");
        value = await api("/api/llm/channels");
        if (!viewScope.isCurrent()) return;
        updateHomeReadback("specialist");
        const fresh = byId("specialistModelAction");
        if (fresh) fresh.textContent = "专用模型与角色控制已回读确认";
      } catch (error) {
        if (!viewScope.isCurrent()) return;
        const current = byId("specialistModelAction") || state;
        current.textContent =
          (submitted ? "设置已提交，但未能确认最新状态：" : "保存失败：") +
          (error.message || String(error));
        current.className = "status bad";
      } finally {
        saving = false;
        unlock();
        if (viewScope.isCurrent() && byId("saveSpecialistModels"))
          byId("saveSpecialistModels").disabled = false;
      }
    };
  };
  const renderRolePage = () => {
    const roles = settings.roles || {};
    const page = rolePages[activeTab];
    const box = byId("rolePage");
    if (!page) {
      box.innerHTML = "";
      return;
    }
    if (activeTab === "home") {
      renderModelHome(roles);
      return;
    }
    if (activeTab === "ocr") {
      box.innerHTML = `${renderOcrChannels(registeredOcrRows(value))}
        <section class="settings-group"><header class="settings-group-head"><h3>默认文字识别模型（OCR）</h3></header>
        <div class="settings-group-body" id="beichenOcrDefault"></div></section>`;
      void bindOcrDefault();
      return;
    }
    const bindingSection = v3ModelMode || generationOnly()
      ? ""
      : `<div class="configSectionBody"><div class="settings-field-grid">${roleBindingFields(roles)}</div>
      <div class="settings-actions"><button id="saveRole">保存${escapeHtml(page.label)}绑定</button></div></div>`;
    box.innerHTML = `${v3ModelMode ? '<span id="roleState" hidden></span>' : `<header class="settings-group-head"><div><h3>${escapeHtml(page.label)}</h3></div><span id="roleState" class="statusPill"></span></header>`}
      ${bindingSection}
      <section class="settings-group channelWorkspace"><header class="settings-group-head"><h3>服务连接</h3>
        <button id="roleNewChannel">新增服务连接</button></header>
        <div class="settings-group-body"><div class="masterDetail">
          <aside class="masterPane"><div id="roleChannelList" class="masterList"></div><div id="roleChannelPager"></div>
            <div id="roleChannelState" class="status"></div></aside>
          <section class="detailPane"><div id="roleChannelEditor"></div></section></div></div></section>`;
    const state = byId("roleState");
    state.textContent = v3ModelMode ? "默认模型与角色开关在“模型概览”中设置" : "未保存";
    state.className = "statusPill " + (v3ModelMode ? "good" : "warn");
    const saveRole = byId("saveRole");
    if (saveRole && activeTab === "vision")
      byId("visionRoleEnabled").indeterminate = settings.vision_binding_problem === "settings_unreadable";
    if (saveRole)
      saveRole.onclick = async () => {
        const button = byId("saveRole");
        try {
          const rolesPayload = {};
          if (activeTab === "chat") {
            if (!byId("rolePrimary").value)
              throw new Error("必须选择默认对话模型");
            rolesPayload.primary_chat = bindingFrom("rolePrimary");
          } else if (activeTab === "vision") {
            rolesPayload.vision = visionBindingFrom("");
          } else if (activeTab === "tts") {
            rolesPayload.tts = bindingFrom(
              "roleTts",
              byId("ttsRoleEnabled").checked,
            );
          } else if (activeTab === "stt") {
            rolesPayload.stt = bindingFrom(
              "roleStt",
              byId("sttRoleEnabled").checked,
            );
          } else if (activeTab === "embedding") {
            rolesPayload.embedding = bindingFrom("roleEmbedding");
          } else {
            rolesPayload.rerank = bindingFrom("roleRerank");
          }
          button.disabled = true;
          settings = await api(
            settingsEndpoint,
            jsonBody({ roles: rolesPayload }),
          );
          value = await api("/api/llm/channels");
          render();
          const fresh = byId("roleState");
          if (fresh) {
            fresh.textContent = "已保存";
            fresh.className = "statusPill good";
          }
        } catch (error) {
          state.textContent = error.message;
          state.className = "statusPill bad";
        } finally {
          if (byId("saveRole")) byId("saveRole").disabled = false;
        }
      };
    channelEditor.mount();
  };
  const channelEditor = createForgeChannelEditor({
    viewScope, rolePages, roleOperationMap, roleChannels, generationOnly, render,
    readsRoleSettings, settingsEndpoint,
    get activeTab() { return activeTab; },
    get catalog() { return value; },
    set catalog(next) { value = next; },
    get settings() { return settings; },
    set settings(next) { settings = next; },
    get saving() { return saving; },
    set saving(next) { saving = next; },
  });
  render();
}
