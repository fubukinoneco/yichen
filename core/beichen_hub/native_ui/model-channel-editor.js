function modelChannelDisplayName(channel) {
  return isBuiltInVitsChannel(channel) ? "vits_aishell3_zh_int8" :
    channel.display_name || channel.channel_id;
}

function canonicalModelChannelJson(value) {
  if (Array.isArray(value)) return value.map(canonicalModelChannelJson);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonicalModelChannelJson(value[key])]));
}

function modelChannelReadbackKey(channel) {
  const { channel_id, provider_id, adapter, channel_role, enabled, base_url, auth_kind,
    max_concurrent, headers, options, models, api_key_present, credential_ref_present } = channel;
  const setValues = items => Array.isArray(items) ? [...new Set(items)].sort() : items;
  return JSON.stringify(canonicalModelChannelJson({
    channel_id, provider_id, adapter, channel_role, enabled, base_url, auth_kind, max_concurrent,
    headers, options, api_key_present, credential_ref_present,
    models: Array.isArray(models) ? models.map(model => ({
      model_id: model.model_id,
      provider_model: model.provider_model,
      operations: setValues(model.operations),
      capabilities: setValues(model.capabilities),
      default_parameters: model.default_parameters,
    })) : models,
  }));
}

const OPENAI_OFFICIAL_CHANNEL_URL = "https://api.openai.com/v1";
const VOLCENGINE_CODING_CHANNEL_URL = "https://ark.cn-beijing.volces.com/api/coding/v3";
const CHAT_COMPLETIONS_VARIANT = "openai_chat_completions";
const normalizeModelChannelUrl = baseUrl => baseUrl.replace(/\/+$/, "").toLowerCase();
const validChatApiVariant = value => value == null || value === "responses" || value === CHAT_COMPLETIONS_VARIANT;

function effectiveOpenAIApiVariant(url, configured) {
  if (url === VOLCENGINE_CODING_CHANNEL_URL) return CHAT_COMPLETIONS_VARIANT;
  return configured ?? (url === OPENAI_OFFICIAL_CHANNEL_URL ? "responses" : CHAT_COMPLETIONS_VARIANT);
}

function expectedModelChannelReadback(payload, previous) {
  // Match the save-time defaults in BeichenApplication._llm_model_spec and ChannelConfig.
  // Do not apply them to readbacks: missing or changed persisted values must still fail.
  const options = { ...payload.options };
  if (payload.adapter === "openai") {
    options.api_variant = effectiveOpenAIApiVariant(normalizeModelChannelUrl(payload.base_url), options.api_variant);
  }
  const models = payload.models.map(model => {
    const capabilities = model.capabilities.map(value => value.trim()).filter(Boolean);
    return { ...model,
      model_id: model.model_id.trim(),
      provider_model: model.provider_model.trim(),
      capabilities: !capabilities.length && model.operations.includes("chat") ? ["tool_calling"] : capabilities,
    };
  });
  return modelChannelReadbackKey({
    ...payload, options, models,
    api_key_present: Boolean(payload.api_key) || previous?.api_key_present === true,
    credential_ref_present: !payload.api_key && previous?.credential_ref_present === true,
  });
}

const MODEL_WINDOW_OPTION = "model_context_window_tokens";
const MODEL_STRUCTURED_OUTPUT = "structured_output";
const MODEL_STREAMING = "streaming";
const CHAT_MODEL_TOGGLES = [
  [MODEL_STRUCTURED_OUTPUT, ".modelStructuredOutput"], [MODEL_STREAMING, ".modelStreaming"],
];
const CHAT_STREAM_ADAPTERS = ["openai", "deepseek", "glm", "qwen", "volcengine"];
const EMPTY_CHAT_CAPABILITIES = "未登记能力，保存会默认登记为支持工具调用。请先选择模型实际支持的能力。";
const MODEL_WINDOW_MIN = 128;
const MODEL_WINDOW_MAX = 2_000_000;

function modelCapabilityTags(text, toggles) {
  return [...new Set(text.split(";").map(value => value.trim())
    .filter(value => value && !toggles.some(([capability]) => capability === value)))];
}

function chatChannelStreaming(adapter, providerId, baseUrl, options) {
  if (!CHAT_STREAM_ADAPTERS.includes(adapter))
    return { reason: "此适配器未登记交互流式传输" };
  if (options === null) return { reason: "请检查连接高级参数（JSON）" };

  const url = normalizeModelChannelUrl(baseUrl);
  const configured = options.api_variant;
  const selectsProtocol = adapter === "openai" || adapter === "volcengine";
  if (selectsProtocol && !validChatApiVariant(configured)) return { reason: "API 类型待修正" };
  // Only the openai adapter is pinned by ChannelConfig at the Coding URL.
  if (adapter === "volcengine" && url === VOLCENGINE_CODING_CHANNEL_URL && configured === "responses")
    return { reason: "火山 Coding 当前配置会使用 Responses API，请核对高级选项中的 API 类型" };

  // The furnace catalog enables these official endpoints separately from the explicit options.
  const automatic = adapter === providerId && (
    adapter === "openai" && /^https:\/\/api\.openai\.com(?::0*443)?\/v1$/.test(url) ||
    adapter === "deepseek" && ["https://api.deepseek.com", "https://api.deepseek.com/v1"].includes(url)
  );
  if (!selectsProtocol && !automatic && configured === "responses")
    return { nativeConfigured: true,
      reason: "实际使用 Chat Completions API，但对话工作台读取的是 Responses 的流式开关，请核对高级参数" };
  const responses = selectsProtocol &&
    (adapter === "openai" ? effectiveOpenAIApiVariant(url, configured) : configured) === "responses";
  const key = responses ? "workbench_interactive_responses_sse" : "workbench_interactive_chat_sse";
  return {
    key, automatic, options, nativeConfigured: true,
    enabled: automatic || options[key] === true,
    protocolLabel: responses ? "Responses API" : "Chat Completions API",
  };
}

function modelWindowTokens(value) {
  return Number.isInteger(value) && value >= MODEL_WINDOW_MIN && value <= MODEL_WINDOW_MAX ? value : null;
}

function modelWindowInputTokens(text) {
  return /^\d+$/.test(text.trim()) ? modelWindowTokens(Number(text)) : null;
}

function modelWindowOptions(options) {
  const configured = options?.[MODEL_WINDOW_OPTION];
  const entries = options === null ? null : configured === undefined ? {} :
    configured && typeof configured === "object" && !Array.isArray(configured) ? configured : null;
  const legacy = [options?.context_window_tokens, options?.context_window]
    .map(modelWindowTokens).filter(value => value !== null);
  return { entries, inherited: legacy.length ? Math.min(...legacy) : null };
}

function configuredModelWindow(entries, id) {
  return Object.hasOwn(entries, id) ? modelWindowTokens(entries[id]) : null;
}

function applyModelWindows(options, models, previousModels, drafts) {
  const { entries } = modelWindowOptions(options);
  const chatModels = models.filter(model => model.operations.includes("chat"));
  if (entries === null) {
    if (chatModels.some(model => drafts.get(model)?.text !== undefined))
      throw new Error("连接高级参数（JSON）中的模型上下文窗口配置不是对象。");
    return;
  }
  const windows = new Map(Object.entries(entries));
  const modelIds = new Set(models.map(model => model.model_id));
  let changed = false;
  // Only remove recognized entries associated with rows actually removed or renamed.
  for (const model of previousModels) {
    if (model.operations?.includes("chat") && !modelIds.has(model.model_id) && configuredModelWindow(entries, model.model_id) !== null)
      changed = windows.delete(model.model_id) || changed;
  }
  for (const model of chatModels) {
    const draft = drafts.get(model);
    if (!draft) continue;
    const id = model.model_id;
    if (draft.text !== undefined) {
      if (!draft.text.trim()) {
        changed = windows.delete(id) || changed;
        continue;
      }
      const window = modelWindowInputTokens(draft.text);
      if (window === null) throw new Error(`模型 ${id} 的上下文窗口必须为 ${MODEL_WINDOW_MIN}–${MODEL_WINDOW_MAX} 的整数。`);
      if (windows.get(id) !== window) {
        windows.set(id, window);
        changed = true;
      }
    } else if (draft.sourceId && draft.sourceId !== id && !windows.has(id)) {
      const window = configuredModelWindow(entries, draft.sourceId);
      if (window !== null) {
        windows.set(id, window);
        changed = true;
      }
    }
  }
  if (changed) {
    if (windows.size) options[MODEL_WINDOW_OPTION] = Object.fromEntries(windows);
    else delete options[MODEL_WINDOW_OPTION];
  }
}

function createForgeChannelEditor(forge) {
  const {
    viewScope, rolePages, roleOperationMap, roleChannels, generationOnly, render,
    readsRoleSettings, settingsEndpoint,
  } = forge;
  const channelNoun = "服务连接";
  const channelIdentifierPattern = /^[!-~]{1,128}$/;
  const clone = (value) => JSON.parse(JSON.stringify(value));
  let selectedRoleChannel = null;
  let editorDirty = false, editorLeaveGuard = () => null, editorHostLeaveGuard = () => null;
  viewScope.onBeforeHostLeave?.(() => editorHostLeaveGuard());
  const mayChangeChannel = () => {
    const guard = editorLeaveGuard();
    if (forge.saving || guard?.kind === "block") return false;
    return !(editorDirty || guard?.kind === "confirm") || confirm(guard?.message || "切换服务连接会放弃当前未保存的设置，是否继续？");
  };
  const channelPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  const modelPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  const modelWindowDrafts = new WeakMap();
  const modelCapabilityOrigins = new WeakMap();
  const opLabel = (operation) =>
    ({
      chat: "对话模型",
      image_understanding: "图像理解模型",
      text_to_speech: "语音合成模型（TTS）",
      speech_to_text: "语音识别模型（STT）",
      embedding: "向量模型（Embedding）",
      rerank: "重排模型（Rerank）",
      image_generation: "图像生成模型",
      video_generation: "视频生成模型",
    })[operation] || operation;
  const parseObject = (id, name) => {
    const text = byId(id).value.trim();
    if (!text) return {};
    const parsed = JSON.parse(text);
    if (!parsed || Array.isArray(parsed) || typeof parsed !== "object")
      throw new Error(name + " 必须是 JSON 对象");
    return parsed;
  };
  const roleTemplateDefaults = {
    volcengine: {
      vision: {},
      tts: {
        resource_id: "seed-tts-2.0",
        tts_format: "pcm",
        tts_sample_rate: 24000,
      },
      stt: { stt_resource_id: "volc.seedasr.sauc.duration" },
    },
  };
  const roleBaseUrls = {
    volcengine: {
      tts: "wss://openspeech.bytedance.com/api/v3/plan/tts/bidirection",
      stt: "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async",
    },
  };
  const providerRoles = {
    openai: ["chat", "image_generation"],
    deepseek: ["chat"],
    ollama: ["chat"],
    qwen: ["chat", "tts", "stt", "embedding"],
    glm: ["chat", "embedding", "rerank", "image_generation", "video_generation"],
    volcengine: ["chat", "vision", "tts", "stt", "embedding"],
  };
  const selectedRoleChannelId = () => selectedRoleChannel?.channel_id || null;

  const renderRoleChannelList = () => {
    const list = byId("roleChannelList");
    if (!list) return;
    const channels = roleChannels();
    const normalized = normalizePageState(channelPage, channels.length);
    const visible = channels.slice(
      (normalized.page - 1) * normalized.pageSize,
      normalized.page * normalized.pageSize,
    );
    list.innerHTML = visible.length
      ? visible
          .map(
            (channel) => `
      <button class="selectChannel ${channel.channel_id === selectedRoleChannelId() ? "selected" : ""}" data-id="${escapeHtml(channel.channel_id)}">
      ${escapeHtml(modelChannelDisplayName(channel))}<span>${escapeHtml(channel.provider_id + " / " + channel.adapter)}
      · ${channel.models.length ? "已配置" : "未配置模型"} · ${channel.models.length} 个模型</span></button>`,
          )
          .join("")
      : '<div class="settings-empty">本页还没有服务连接。</div>';
    document.querySelectorAll("#roleChannelList .selectChannel").forEach(
      (button) =>
        (button.onclick = () => {
          if (!mayChangeChannel() || !viewScope.isCurrent()) return;
          selectedRoleChannel = clone(
            forge.catalog.channels.find(
              (item) => item.channel_id === button.dataset.id,
            ) || null,
          );
          editorDirty = false;
          modelPage.page = 1;
          renderRoleChannelList();
          renderRoleEditor();
        }),
    );
    renderPager(
      byId("roleChannelPager"),
      channelPage,
      channels.length,
      (next) => {
        Object.assign(channelPage, next);
        renderRoleChannelList();
      },
      { label: "服务连接", hideSingleItem: true },
    );
  };
  const { renderVitsEditor, renderSovitsEditor } = createLocalSpeechEditors({
    get channels() { return forge.catalog; },
    set channels(channels) { forge.catalog = channels; },
    set selectedChannel(channel) { selectedRoleChannel = channel; },
    isCurrent: viewScope.isCurrent,
    onCleanup: viewScope.onCleanup,
    onBeforeLeave: viewScope.onBeforeLeave,
    setHostLeaveGuard: guard => { editorHostLeaveGuard = guard; },
    markSaved: () => { editorDirty = false; },
    markDirty: () => { editorDirty = true; },
    setLeaveGuard: guard => { editorLeaveGuard = guard; },
  }, renderRoleChannelList);
  const renderRoleEditor = () => {
    if (!viewScope.isCurrent()) return;
    editorHostLeaveGuard = () => null;
    const box = byId("roleChannelEditor");
    const channel = selectedRoleChannel;
    const markEditorDirty = event => {
      if (event?.target?.type === "file" || event?.target?.closest?.("#sovitsPreparePanel, #roleModelPager")) return;
      editorDirty = true;
      box.querySelectorAll(".testModelConnection").forEach(button => {
        button.dataset.testDirty = "true"; button.disabled = true; button.title = "请先保存服务连接";
        const state = button.parentElement.querySelector(".modelConnectionTestState");
        if (state) state.textContent = "";
      });
    };
    box.oninput = markEditorDirty;
    box.onchange = markEditorDirty;
    if (!channel) {
      box.innerHTML =
        '<div class="settings-empty">未选择服务连接。</div>';
      return;
    }
    if (channel.adapter === "gpt_sovits_minimal") {
      renderSovitsEditor(box, channel);
      return;
    }
    if (isBuiltInVitsChannel(channel)) {
      renderVitsEditor(box, channel);
      return;
    }
    const roleOp = roleOperationMap[forge.activeTab];
    const locked = channel.system_managed === true;
    const savedBeforeEdit = forge.catalog.channels.find(item => item.channel_id === channel.channel_id);
    const hasOpenAIProtocol = channel.adapter === "openai" && ["chat", "vision"].includes(forge.activeTab);
    const advancedFields = `<details class="advancedFields"><summary>${forge.activeTab === "chat" ? "请求头与连接高级参数" : "请求头与服务商选项"}</summary><div class="settings-field-grid">
          <label class="settings-field"><span>请求头（JSON）</span><textarea id="headersJson">${escapeHtml(JSON.stringify(channel.headers || {}, null, 2))}</textarea><small>不能在这里覆盖认证信息、请求目标主机、消息长度或传输方式。</small></label>
          <label class="settings-field"><span>连接高级参数（JSON）</span><textarea id="optionsJson">${escapeHtml(JSON.stringify(channel.options || {}, null, 2))}</textarea></label>
        </div></details>`;
    box.innerHTML = `<fieldset class="managedEditor" ${locked ? "disabled" : ""}><header class="settings-group-head"><div><h2>${escapeHtml(channel.channel_id || "新服务连接")}</h2>
      <p>${channel.channel_id ? "连接 ID 保存后不可更改。" : "服务连接需完成配置并保存，才能加入运行配置。"}</p></div>
      </header>
      <div class="settings-group-body"><div class="settings-field-grid">
        <label class="settings-field"><span>连接 ID</span><input id="chId" value="${escapeHtml(channel.channel_id || "")}" readonly></label>
        <label class="settings-field"><span>类型</span><input value="${escapeHtml(opLabel(roleOp))}" readonly></label>
        <label class="settings-field"><span>服务商 ID</span><input id="providerId" value="${escapeHtml(channel.provider_id || "")}"></label>
        <label class="settings-field"><span>适配器</span><input id="adapter" value="${escapeHtml(channel.adapter || "")}" readonly></label>
        <label class="settings-field"><span>最大并发</span><input id="maxConcurrent" type="number" min="1" value="${escapeHtml(channel.max_concurrent ?? 1)}"></label>
        <label class="settings-field"><span>Base URL</span><input id="baseUrl" value="${escapeHtml(channel.base_url || "")}"></label>
        ${hasOpenAIProtocol ? `<label class="settings-field"><span>API 类型</span><select id="openaiApiVariant">
          <option value="">自动（按连接地址）</option>
          <option value="responses">Responses API</option>
          <option value="openai_chat_completions">Chat Completions API</option>
        </select><small>OpenAI 官方默认使用 Responses；兼容服务按其支持的接口选择。</small></label>` : ""}
        <label class="settings-field"><span>API Key</span>
          <input id="apiKey" type="password" autocomplete="new-password" spellcheck="false"
            ${channel.auth_kind === "none" ? "disabled" : ""}
            placeholder="${channel.api_key_present ? "API Key 已保存，留空保持不变" : channel.credential_ref_present ? "检测到旧版环境变量引用，请直接粘贴 API Key" : "直接粘贴服务商 API Key"}"></label>
        ${
          forge.activeTab === "tts"
            ? `
        <label class="settings-field"><span>默认音色（仅此连接）</span><input id="channelVoice" maxlength="128"
          value="${escapeHtml((channel.options || {}).voice || "")}"
          placeholder="火山：zh_female_gaolengyujie_uranus_bigtts；Qwen：Cherry；本地：speaker-66"></label>
        <p class="muted" style="grid-column:1/-1">请填写对应服务的官方音色名；speaker-0~173 只适用于本地语音合成服务。</p>`
            : ""
        }</div>
        ${advancedFields}
        <div class="settings-group-head" style="padding-left:0;padding-right:0;margin-top:18px"><div><h3>${escapeHtml(opLabel(roleOp))}</h3>
          <p>新增模型登记为 ${escapeHtml(opLabel(roleOp))}。</p></div><button id="addRoleChannelModel" class="secondary" type="button">新增模型</button></div>
        ${forge.activeTab === "chat" ? `<label class="modelCapabilityToggle chatChannelStreaming">
          <input id="channelInteractiveSse" type="checkbox" aria-describedby="channelInteractiveSseState">
          <span><strong>允许对话工作台对此连接使用流式输出</strong><small id="channelInteractiveSseState"></small></span></label>` : ""}
        <div id="roleChannelModels" class="modelList"></div><div id="roleModelPager"></div>
        <div class="settings-actions" style="margin-top:16px"><button id="saveRoleChannel">保存并重新加载配置（热重载）</button>
          ${savedBeforeEdit ? '<button id="deleteRoleChannel" class="danger">删除服务连接</button>' : ""}
          <div id="roleChannelActionState" class="status"></div></div></div></fieldset>`;
    if (hasOpenAIProtocol) {
      const protocol = byId("openaiApiVariant"), options = byId("optionsJson");
      const syncProtocol = () => {
        try {
          const parsed = parseObject("optionsJson", "Options");
          const fixed = forge.activeTab === "chat" && validChatApiVariant(parsed.api_variant) &&
            normalizeModelChannelUrl(byId("baseUrl").value) === VOLCENGINE_CODING_CHANNEL_URL;
          const variant = fixed ? CHAT_COMPLETIONS_VARIANT : (parsed.api_variant ?? "");
          protocol.querySelector("[data-preserved-variant]")?.remove();
          if (!["", "responses", "openai_chat_completions"].includes(variant)) {
            const preserved = document.createElement("option");
            preserved.value = String(variant); preserved.textContent = `当前值：${variant}`;
            preserved.dataset.preservedVariant = "true"; protocol.append(preserved);
          }
          protocol.value = String(variant); protocol.disabled = locked || fixed;
          protocol.title = fixed ? "当前连接地址固定使用 Chat Completions。" : "";
        } catch {
          protocol.disabled = true; protocol.title = "请先修正高级选项中的 JSON";
        }
      };
      protocol.onchange = () => {
        const parsed = parseObject("optionsJson", "Options");
        if (protocol.value) parsed.api_variant = protocol.value;
        else delete parsed.api_variant;
        options.value = JSON.stringify(parsed, null, 2);
        if (forge.activeTab === "chat") syncChannelStreaming();
      };
      options.oninput = syncProtocol;
      if (forge.activeTab === "chat") byId("baseUrl").addEventListener("input", syncProtocol);
      syncProtocol();
    }
    if (forge.activeTab === "chat") {
      const sse = byId("channelInteractiveSse");
      sse.onchange = () => {
        const state = readChannelStreaming();
        if (!locked && !state.automatic && state.key) {
          state.options[state.key] = sse.checked;
          byId("optionsJson").value = JSON.stringify(state.options, null, 2);
        }
        syncChannelStreaming();
      };
      byId("optionsJson").addEventListener("input", () => {
        const options = readModelWindowOptions();
        byId("roleChannelModels").querySelectorAll(".modelRow").forEach(row => syncModelWindow(row, options));
        syncChannelStreaming();
      });
      byId("baseUrl").addEventListener("input", syncChannelStreaming);
      byId("providerId").addEventListener("input", syncChannelStreaming);
      syncChannelStreaming();
    }
    renderRoleChannelModels();
    byId("addRoleChannelModel").onclick = () => {
      if (!tryCommitVisibleModels()) return;
      editorDirty = true;
      selectedRoleChannel.models = selectedRoleChannel.models || [];
      const model = {
        model_id: "",
        provider_model: "",
        operations: [roleOp],
        capabilities: [],
        default_parameters: {},
      };
      modelCapabilityOrigins.set(model, null);
      selectedRoleChannel.models.push(model);
      modelPage.page = Math.ceil(
        selectedRoleChannel.models.length / modelPage.pageSize,
      );
      renderRoleChannelModels();
      byId("roleChannelModels")
        .lastElementChild?.querySelector(".modelId")
        ?.focus();
    };
    byId("saveRoleChannel").onclick = async () => {
      if (forge.saving || locked || !viewScope.isCurrent()) return;
      const button = byId("saveRoleChannel"),
        actionState = byId("roleChannelActionState"),
        fields = button.closest("fieldset");
      let submitted = false;
      try {
        const channelId = byId("chId").value.trim();
        const providerId = byId("providerId").value.trim();
        const adapter = byId("adapter").value.trim();
        if (!channelId || !providerId || !adapter)
          throw new Error("连接 ID、服务商 ID 和适配器不能为空");
        commitVisibleModels();
        const models = (selectedRoleChannel.models || []).map(
          (model, index) => {
            if (!model.model_id || !model.provider_model)
              throw new Error(`模型 ${index + 1} 的 ID 和服务商模型名不能为空`);
            if (needsExplicitModelCapabilities(model))
              throw new Error(`模型 ${index + 1}（${model.model_id}）：${EMPTY_CHAT_CAPABILITIES}`);
            if (!model.default_parameters || typeof model.default_parameters !== "object" || Array.isArray(model.default_parameters))
              throw new Error(`模型 ${index + 1} 的默认参数必须是 JSON 对象`);
            return model;
          },
        );
        if (!models.length)
          throw new Error("至少需要一个" + opLabel(roleOp) + "模型");
        if (new Set(models.map(model => model.model_id)).size !== models.length)
          throw new Error("同一服务连接内的模型 ID 不能重复");
        const mergedOptions = parseObject("optionsJson", "连接高级参数（JSON）");
        if (forge.activeTab === "chat") applyModelWindows(mergedOptions, models, savedBeforeEdit?.models || [], modelWindowDrafts);
        const headers = parseObject("headersJson", "请求头（JSON）");
        if (Object.values(headers).some(value => typeof value !== "string"))
          throw new Error("请求头（JSON）的值必须是字符串");
        const maxConcurrent = Number(byId("maxConcurrent").value || 1);
        if (!Number.isInteger(maxConcurrent) || maxConcurrent < 1 || maxConcurrent > 32)
          throw new Error("最大并发必须是 1–32 的整数");
        const explicitlyDisabled = savedBeforeEdit?.activation_explicit === true && !savedBeforeEdit.enabled;
        if (!explicitlyDisabled && models.length && mergedOptions.configuration_state === "missing_model" &&
            !["local_speech", "local_placeholder", "gpt_sovits_minimal"].includes(adapter)) {
          delete mergedOptions.configuration_state;
        }
        if (forge.activeTab === "tts") {
          const channelVoice = byId("channelVoice").value.trim();
          if (channelVoice) mergedOptions.voice = channelVoice;
          else delete mergedOptions.voice;
        }
        const requestPayload = {
          original_channel_id: savedBeforeEdit?.channel_id ?? null,
          channel_id: channelId,
          provider_id: providerId,
          adapter,
          channel_role: forge.activeTab,
          // Creation activates a completed channel. On edit, honor an explicit choice
          // or the same availability rules as ConfigStore.available_channels.
          enabled: !savedBeforeEdit || (savedBeforeEdit.activation_explicit
            ? savedBeforeEdit.enabled : !["missing_model", "unavailable"].includes(mergedOptions.configuration_state)),
          base_url: byId("baseUrl").value,
          auth_kind: channel.auth_kind || "bearer",
          api_key: byId("apiKey").disabled ? "" : byId("apiKey").value.trim(),
          max_concurrent: maxConcurrent,
          headers,
          options: mergedOptions,
          models,
        };
        const expected = expectedModelChannelReadback(requestPayload, savedBeforeEdit);
        fields.disabled = true;
        forge.saving = true;
        actionState.className = "status";
        actionState.textContent = "正在保存并重新加载配置…";
        const saved = await api("/api/llm/channels", jsonBody(requestPayload));
        submitted = true;
        if (!viewScope.isCurrent()) return;
        const confirmed = await api("/api/llm/channels");
        const savedChannel = (saved.channels || []).find(
          (item) => item.channel_id === channelId,
        );
        const confirmedChannel = (confirmed.channels || []).find(
          (item) => item.channel_id === channelId,
        );
        if (
          !savedChannel ||
          !confirmedChannel ||
          modelChannelReadbackKey(savedChannel) !== expected ||
          modelChannelReadbackKey(confirmedChannel) !== expected
        )
          throw new Error("重新读取的服务连接与提交的配置不一致");
        const nextSettings = readsRoleSettings ? await api(settingsEndpoint) : forge.settings;
        if (!viewScope.isCurrent()) return;
        forge.catalog = confirmed;
        forge.settings = nextSettings;
        selectedRoleChannel = clone(confirmedChannel);
        editorDirty = false;
        render();
        byId("roleChannelState").textContent = "服务连接已保存，配置已重新加载并读取确认";
      } catch (error) {
        if (!viewScope.isCurrent()) return;
        const current = byId("roleChannelActionState") || actionState;
        current.textContent =
          (submitted ? "设置已提交，但还不能确认结果。请先刷新核对：" : "保存失败：") +
          (error.message || String(error));
        current.className = "status bad";
      } finally {
        forge.saving = false;
        if (viewScope.isCurrent() && fields.isConnected) fields.disabled = false;
      }
    };
    const del = byId("deleteRoleChannel");
    if (del)
      del.onclick = async () => {
        if (forge.saving || !viewScope.isCurrent()) return;
        if (!confirm("确认删除这个" + channelNoun + "？")) return;
        let submitted = false;
        try {
          del.disabled = true;
          forge.saving = true;
          await api(
            "/api/llm/channels/delete",
            jsonBody({ channel_id: channel.channel_id }),
          );
          submitted = true;
          forge.catalog = await api("/api/llm/channels");
          if (
            forge.catalog.channels.some(
              (item) => item.channel_id === channel.channel_id,
            )
          )
            throw new Error("重新读取设置后，此服务连接仍存在");
          if (readsRoleSettings) forge.settings = await api(settingsEndpoint);
          if (!viewScope.isCurrent()) return;
          selectedRoleChannel = null;
          editorDirty = false;
          render();
          byId("roleChannelState").textContent = "服务连接已删除，并已重新读取确认";
        } catch (error) {
          if (!viewScope.isCurrent()) return;
          const state = byId("roleChannelActionState");
          if (state)
            state.textContent =
              (submitted ? "已提交删除，但还不能确认结果。请先刷新核对：" : "删除失败：") +
              (error.message || String(error));
          if (del.isConnected) del.disabled = false;
        } finally {
          forge.saving = false;
        }
      };
  };
  const chatModelControls = (model) => forge.activeTab === "chat" && model.operations?.includes("chat");
  const readChannelStreaming = () => {
    let options;
    try { options = parseObject("optionsJson", "Options"); }
    catch { options = null; }
    return chatChannelStreaming(selectedRoleChannel.adapter, byId("providerId").value.trim(), byId("baseUrl").value, options);
  };
  const syncChannelStreaming = () => {
    const state = readChannelStreaming();
    const checkbox = byId("channelInteractiveSse");
    checkbox.checked = state.enabled === true;
    checkbox.disabled = !state.key || state.automatic || selectedRoleChannel.system_managed === true;
    byId("channelInteractiveSseState").textContent = state.reason ||
      `${state.protocolLabel} · ${state.automatic ? "官方默认开启" : "只作用于此连接中已勾选流式输出的模型"}`;
    byId("roleChannelModels").querySelectorAll(".modelRow").forEach(row => syncModelStreaming(row, state));
  };
  const modelCapabilityOrigin = model => modelCapabilityOrigins.has(model) ? modelCapabilityOrigins.get(model) : (model.capabilities || []);
  // The native save replaces every model row, including ones not on the current page.
  const needsExplicitModelCapabilities = (model, capabilities = model.capabilities) =>
    modelCapabilityOrigin(model) !== null && model.operations?.includes("chat") &&
    !capabilities?.some(value => value.trim());
  const readModelCapabilityDraft = (row, model) => {
    const streamingToggle = row.querySelector(".modelStreaming");
    const toggles = streamingToggle ? CHAT_MODEL_TOGGLES : [];
    const capabilities = modelCapabilityTags(row.querySelector(".modelCaps").value, toggles);
    for (const [capability, selector] of toggles) {
      if (row.querySelector(selector).checked) capabilities.push(capability);
    }
    const streaming = streamingToggle?.checked === true;
    const previous = model.capabilities || [];
    const origin = modelCapabilityOrigin(model);
    let problem = "";
    if (streaming && capabilities.every(cap => cap === MODEL_STREAMING) && !origin?.length) {
      if (origin === null) capabilities.unshift("tool_calling");
      else problem = "此旧模型未登记能力。请先确认其他能力标签，再开启流式输出。";
    } else if (streamingToggle && origin !== null && !capabilities.length &&
        (origin?.includes(MODEL_STREAMING) || previous.includes(MODEL_STREAMING))) {
      // Saving an empty chat capability set would assign tool_calling in the channel owner.
      problem = "取消流式输出后没有其他能力，将被默认登记为支持工具调用。请先确认其他能力标签。";
    }
    const unchanged = capabilities.length === previous.length && capabilities.every(cap => previous.includes(cap));
    return { capabilities: unchanged ? previous : capabilities, streaming, problem };
  };
  const syncModelStreaming = (row, state) => {
    const checkbox = row.querySelector(".modelStreaming");
    if (!checkbox) return;
    const model = selectedRoleChannel.models[Number(row.dataset.modelIndex)];
    const draft = readModelCapabilityDraft(row, model);
    const problem = draft.problem || (needsExplicitModelCapabilities(model, draft.capabilities) ? EMPTY_CHAT_CAPABILITIES : "");
    checkbox.setAttribute("aria-invalid", String(Boolean(problem)));
    row.querySelector(".modelStreamingState").textContent = problem ||
      (!draft.streaming ? "本机北辰中枢（AI）和对话工作台：未开启" : !state.nativeConfigured ? state.reason :
        `本机北辰中枢（AI）：已配置 · 对话工作台：${state.enabled ? "已配置" : state.reason || "连接未开启流式输出"}`);
  };
  const readModelWindowOptions = () => {
    try { return modelWindowOptions(parseObject("optionsJson", "Options")); }
    catch { return modelWindowOptions(null); }
  };
  const syncModelWindow = (row, options = readModelWindowOptions()) => {
    const input = row.querySelector(".modelWindow");
    if (!input) return;
    const model = selectedRoleChannel.models[Number(row.dataset.modelIndex)];
    const draft = modelWindowDrafts.get(model);
    const { entries, inherited } = options;
    const id = row.querySelector(".modelId").value.trim();
    if (input.dataset.edited !== "true") {
      const reference = entries && Object.hasOwn(entries, id) ? id : (draft?.sourceId || model.model_id);
      const saved = entries === null ? null : configuredModelWindow(entries, reference);
      input.value = draft?.text ?? (saved === null ? "" : String(saved));
    }
    input.disabled = entries === null;
    const invalid = Boolean(input.value.trim()) && modelWindowInputTokens(input.value) === null;
    input.setAttribute("aria-invalid", String(invalid));
    input.placeholder = inherited === null ? "未设置" : "沿用连接配置";
    const inheritedText = inherited === null ? "" : `${inherited.toLocaleString("zh-CN")} token`;
    row.querySelector(".modelWindowHint").textContent = entries === null ? "请先核对连接高级参数（JSON）中的模型窗口配置。"
      : invalid ? `请输入 ${MODEL_WINDOW_MIN} 至 ${MODEL_WINDOW_MAX.toLocaleString("zh-CN")} 的整数。`
        : input.value.trim() ? `只限制此连接中的此模型，不更改对话窗口。${inheritedText ? `留空沿用 ${inheritedText}。` : ""}`
          : inheritedText ? `沿用连接配置：${inheritedText}。`
            : "选填。已有的连接上限仍有效；没有连接上限时按对话窗口规划。";
  };
  const roleChannelModelHtml = (model, index) => {
    const chatControls = chatModelControls(model);
    const capabilities = model.capabilities || [];
    const otherCapabilities = chatControls ? capabilities.filter(cap => !CHAT_MODEL_TOGGLES.some(([managed]) => managed === cap)) : capabilities;
    return `<section class="modelRow" data-model-index="${index}"><header class="modelRowHeader"><strong>模型 ${index + 1}</strong>
      ${generationOnly() ? "" : modelConnectionTestHtml(selectedRoleChannel, model)}
      <button class="danger removeRoleChannelModel" type="button">删除</button></header>
    <div class="modelRowBody"><div class="settings-field-grid">
      <label class="settings-field"><span>模型 ID</span><input class="modelId" value="${escapeHtml(model.model_id || "")}"
        placeholder="易辰用来区分模型的唯一 ID"></label>
      <label class="settings-field"><span>服务商模型名</span><input class="providerModel" value="${escapeHtml(model.provider_model || "")}"
        placeholder="调用服务时使用的模型名称"></label>
      ${chatControls ? `
      <label class="settings-field"><span id="model-window-label-${index}">上下文窗口（token）</span>
        <input class="modelWindow" type="text" inputmode="numeric" aria-labelledby="model-window-label-${index}" aria-describedby="model-window-hint-${index}">
        <small class="modelWindowHint" id="model-window-hint-${index}"></small></label>
      <label class="modelCapabilityToggle"><input class="modelStructuredOutput" type="checkbox" ${capabilities.includes(MODEL_STRUCTURED_OUTPUT) ? "checked" : ""}>
        <span><strong>支持结构化输出</strong><small>仅在模型支持 JSON 对象输出时勾选。</small></span></label>
      <label class="modelCapabilityToggle"><input class="modelStreaming" type="checkbox"
        ${capabilities.includes(MODEL_STREAMING) ? "checked" : ""} aria-describedby="model-stream-state-${index}">
        <span><strong>流式输出</strong><small id="model-stream-state-${index}" class="modelStreamingState"></small></span></label>
      ` : ""}
      ${selectedRoleChannel?.adapter === "openai" && ["chat", "vision"].includes(forge.activeTab) ? `
      <label class="openaiReasoningToggle"><input class="reasoningEnabled" type="checkbox"><span><strong>自定义推理强度</strong>
        <small>如果模型不支持此选项，请关闭。关闭后不会发送推理强度参数。</small></span></label>
      <label class="settings-field"><span>推理强度</span><select class="reasoningEffort" disabled></select>
        <small class="reasoningState" role="status"></small></label>
      ` : ""}
      <details class="advancedFields" style="grid-column:1/-1"><summary>能力与模型高级参数</summary><div class="settings-field-grid">
       <label class="settings-field"><span>${chatControls ? "其他能力标签" : "能力标签"} <small>多个标签用 ; 分隔</small></span>
         <input class="modelCaps" value="${escapeHtml(otherCapabilities.join(";"))}"></label>
      <label class="settings-field"><span>默认参数 JSON</span><textarea class="modelParams">${escapeHtml(
        JSON.stringify(model.default_parameters || {}, null, 2),
      )}</textarea></label></div></details>
    </div></div></section>`;
  };
  const renderRoleChannelModels = () => {
    const host = byId("roleChannelModels");
    if (!host) return;
    const models = selectedRoleChannel?.models || [];
    const normalized = normalizePageState(modelPage, models.length);
    const start = (normalized.page - 1) * normalized.pageSize;
    host.innerHTML =
      models
        .slice(start, start + normalized.pageSize)
        .map((model, index) => roleChannelModelHtml(model, start + index))
        .join("") ||
      '<div class="settings-empty">此服务连接还没有模型。</div>';
    const windowOptions = forge.activeTab === "chat" ? readModelWindowOptions() : null;
    const channelStreaming = forge.activeTab === "chat" ? readChannelStreaming() : null;
    host.querySelectorAll(".modelRow").forEach(row => {
      const window = row.querySelector(".modelWindow");
      if (window) {
        syncModelWindow(row, windowOptions);
        window.oninput = () => { window.dataset.edited = "true"; syncModelWindow(row); };
        row.querySelector(".modelId").addEventListener("input", () => syncModelWindow(row));
        const caps = row.querySelector(".modelCaps");
        const syncStreaming = () => syncModelStreaming(row, readChannelStreaming());
        caps.addEventListener("input", syncStreaming);
        caps.addEventListener("change", () => {
          caps.value = modelCapabilityTags(caps.value, CHAT_MODEL_TOGGLES).join(";");
          syncStreaming();
        });
        for (const [, selector] of CHAT_MODEL_TOGGLES) row.querySelector(selector).addEventListener("change", syncStreaming);
        syncModelStreaming(row, channelStreaming);
      }
      const toggle = row.querySelector(".reasoningEnabled");
      if (!toggle) return;
      const effort = row.querySelector(".reasoningEffort"), parameters = row.querySelector(".modelParams");
      const providerModel = row.querySelector(".providerModel"), state = row.querySelector(".reasoningState");
      const sync = () => {
        const current = readOpenAIReasoning(parameters.value), options = openAIReasoningOptions(providerModel.value);
        toggle.checked = current.enabled; toggle.disabled = current.parameters === null;
        effort.disabled = current.parameters === null || !current.enabled;
        effort.replaceChildren(...options.map(value => new Option(value, value)));
        if (!options.includes(current.effort)) effort.add(new Option(`当前值：${current.effort}`, current.effort));
        effort.value = current.effort;
        const known = /^(?:gpt-6-(?:astra|sol|luna)|gpt-6\.1-(?:sol|terra))(?:-\d{4}-\d{2}-\d{2})?$/.test(providerModel.value.trim());
        state.textContent = current.error || (current.enabled && known && !options.includes(current.effort)
          ? "请改选此模型支持的档位，或关闭指定档位。" : "");
      };
      toggle.onchange = () => { parameters.value = writeOpenAIReasoning(parameters.value, toggle.checked, effort.value); sync(); };
      effort.onchange = () => { parameters.value = writeOpenAIReasoning(parameters.value, true, effort.value); sync(); };
      parameters.oninput = sync; providerModel.addEventListener("input", sync); sync();
    });
    host.querySelectorAll(".removeRoleChannelModel").forEach(
      (button) =>
        (button.onclick = () => {
          if (!tryCommitVisibleModels()) return;
          editorDirty = true;
          const index = Number(button.closest(".modelRow").dataset.modelIndex);
          if (Number.isSafeInteger(index))
            selectedRoleChannel.models.splice(index, 1);
          renderRoleChannelModels();
        }),
    );
    const savedChannel = forge.catalog.channels.find(item => item.channel_id === selectedRoleChannel?.channel_id);
    bindModelConnectionTests(host, selectedRoleChannel, Boolean(savedChannel && !editorDirty &&
      JSON.stringify(savedChannel.models) === JSON.stringify(selectedRoleChannel.models)));
    renderPager(
      byId("roleModelPager"),
      modelPage,
      models.length,
      (next) => {
        commitVisibleModels();
        Object.assign(modelPage, next);
        renderRoleChannelModels();
      },
      { label: "模型" },
    );
  };
  const tryCommitVisibleModels = () => {
    try { commitVisibleModels(); return true; }
    catch (error) {
      const state = byId("roleChannelActionState");
      state.textContent = "模型参数格式不正确，当前输入已保留：" + error.message;
      state.className = "status bad";
      return false;
    }
  };
  const commitVisibleModels = () => {
    const host = byId("roleChannelModels");
    if (!host || !selectedRoleChannel) return;
    const models = selectedRoleChannel.models || [];
    const normalized = normalizePageState(modelPage, models.length);
    const start = (normalized.page - 1) * normalized.pageSize;
    const visible = [...host.querySelectorAll(".modelRow")].map(row => {
      const index = Number(row.dataset.modelIndex);
      const before = models[index];
      const { capabilities, problem } = readModelCapabilityDraft(row, before);
      if (problem) throw new Error(`模型 ${index + 1}：${problem}`);
      const model = {
        model_id: row.querySelector(".modelId").value.trim(),
        provider_model: row.querySelector(".providerModel").value.trim(),
        operations: before.operations?.length ? [...before.operations] : [roleOperationMap[forge.activeTab]],
        capabilities,
        default_parameters: JSON.parse(row.querySelector(".modelParams").value || "{}"),
      };
      modelCapabilityOrigins.set(model, modelCapabilityOrigin(before));
      const window = row.querySelector(".modelWindow");
      if (window) {
        const previous = modelWindowDrafts.get(before) || { sourceId: before.model_id };
        const text = window.dataset.edited === "true" ? window.value : previous.text;
        if (text !== undefined && text.trim() && modelWindowInputTokens(text) === null)
          throw new Error(`模型 ${index + 1} 的上下文窗口必须为 ${MODEL_WINDOW_MIN}–${MODEL_WINDOW_MAX} 的整数。`);
        modelWindowDrafts.set(model, { ...previous, text });
      }
      return model;
    });
    selectedRoleChannel.models = [
      ...models.slice(0, start),
      ...visible,
      ...models.slice(start + host.querySelectorAll(".modelRow").length),
    ];
  };
  const openRoleNewChannelDialog = () => {
    if (!mayChangeChannel() || !viewScope.isCurrent()) return;
    const templates = (forge.catalog.templates || []).filter((template) =>
      (providerRoles[template.provider_id] || []).includes(forge.activeTab),
    );
    const host = byId("channelModalHost");
    if (!templates.length) {
      byId("roleChannelState").textContent = "没有可用的服务连接默认方案。";
      return;
    }
    const previousFocus = document.activeElement;
    host.innerHTML = `<dialog class="xModal small settings-dialog" aria-labelledby="newChannelTitle">
      <h2 id="newChannelTitle">新增服务连接 · ${escapeHtml(rolePages[forge.activeTab].label)}</h2>
      <p class="muted">选择服务商的默认方案，并设置本机唯一的连接 ID。此连接登记为${escapeHtml(opLabel(roleOperationMap[forge.activeTab]))}服务。</p>
      <label for="newChannelTemplate">默认方案</label><select id="newChannelTemplate">${templates
        .map(
          (template) => `
        <option value="${escapeHtml(template.provider_id)}">${escapeHtml(template.provider_id)} · ${escapeHtml(template.adapter)}</option>`,
        )
        .join("")}</select>
      <label for="newChannelName">连接 ID（ASCII）</label><input id="newChannelName" maxlength="128" pattern="[!-~]{1,128}"
        spellcheck="false" autocapitalize="off" placeholder="例如 volcengine_tts_1">
      <div class="settings-actions"><button id="confirmNewChannel">继续配置</button><button id="cancelNewChannel" class="secondary">取消</button></div>
      <p id="newChannelError" class="dangerText" role="alert"></p></dialog>`;
    const dialog = host.querySelector("dialog");
    const initialTemplate = byId("newChannelTemplate").value;
    const unregisterLeave = viewScope.onBeforeHostLeave?.(() => dialog.open
      && (byId("newChannelName").value || byId("newChannelTemplate").value !== initialTemplate)
      ? { kind: "confirm", message: "新服务连接仍有未保存的配置。" } : null);
    const closeDialog = () => {
      unregisterLeave?.();
      if (dialog.open) dialog.close();
      host.replaceChildren();
      if (previousFocus?.isConnected) previousFocus.focus({ preventScroll: true });
    };
    dialog.oncancel = (event) => { event.preventDefault(); closeDialog(); };
    byId("cancelNewChannel").onclick = closeDialog;
    byId("confirmNewChannel").onclick = () => {
      const providerId = byId("newChannelTemplate").value;
      const channelId = byId("newChannelName").value;
      if (!channelIdentifierPattern.test(channelId)) {
        byId("newChannelError").textContent =
          "连接 ID 只能使用 1-128 个 ASCII 可见字符，不能包含空格、中文或控制字符。";
        return;
      }
      if (forge.catalog.channels.some((channel) => channel.channel_id === channelId)) {
        byId("newChannelError").textContent =
          "连接 ID 已存在，请使用其他 ID。";
        return;
      }
      const template = templates.find(
        (item) => item.provider_id === providerId,
      );
      if (!template) {
        byId("newChannelError").textContent = "选择的默认方案不可用。";
        return;
      }
      selectedRoleChannel = clone(template);
      selectedRoleChannel.channel_id = channelId;
      selectedRoleChannel.channel_role = forge.activeTab;
      selectedRoleChannel.enabled = true;
      editorDirty = true;
      selectedRoleChannel.models = [];
      const roleDefaults =
        (roleTemplateDefaults[providerId] || {})[forge.activeTab] || {};
      selectedRoleChannel.options = {
        ...(selectedRoleChannel.options || {}),
        ...roleDefaults,
      };
      const roleBaseUrl = (roleBaseUrls[providerId] || {})[forge.activeTab];
      if (roleBaseUrl) selectedRoleChannel.base_url = roleBaseUrl;
      selectedRoleChannel.api_key_present = false;
      selectedRoleChannel.credential_ref_present = false;
      selectedRoleChannel.credential_ready =
        selectedRoleChannel.auth_kind === "none";
      closeDialog();
      renderRoleChannelList();
      renderRoleEditor();
    };
    dialog.showModal();
    byId("newChannelName").focus();
  };

  return {
    get dirty() { return editorDirty; },
    resetSelection() {
      if (!mayChangeChannel()) return false;
      selectedRoleChannel = null;
      editorDirty = false;
      return true;
    },
    mount() {
      const channels = roleChannels();
      if (!channels.some(channel => channel.channel_id === selectedRoleChannelId()))
        selectedRoleChannel = channels.length ? clone(channels[0]) : null;
      byId("roleNewChannel").onclick = openRoleNewChannelDialog;
      renderRoleChannelList();
      renderRoleEditor();
    },
  };
}
