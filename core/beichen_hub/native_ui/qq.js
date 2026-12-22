function routeSelectHtml(routes, channelId, modelId) {
  const blank = '<option value="">不选择模型</option>';
  const options = routes
    .map((r) => {
      const value = routeValue(r);
      const selected =
        channelId && modelId && value === JSON.stringify([channelId, modelId])
          ? " selected"
          : "";
      return `<option value="${escapeHtml(value)}"${selected}>${escapeHtml(
        routeLabel(r),
      )}</option>`;
    })
    .join("");
  return blank + options;
}
function qqListenerSummary(health) {
  const address = (host, port, path) =>
    host && port ? `${host}:${port}${path || ""}` : "未监听";
  return {
    statusLabel:
      health.status === "degraded" && health.bind_fallback_error
        ? "监听范围降级"
        : null,
    connectionLabel: health.connected_clients > 0 ? "已连接" : "未连接",
    configuredAddress: address(health.host, health.port, health.path),
    actualAddress: ["healthy", "degraded"].includes(health.status)
      ? address(health.bound_host, health.bound_port, health.bound_path)
      : health.status === "stopped"
        ? "未监听"
        : "还不能确认",
  };
}
async function loadQQV3() {
  const read = typeof readSiblingSettings === "function" ? readSiblingSettings : api;
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  let [napcat, onebot] = await Promise.all([
    read("/api/napcat/settings"),
    read("/api/onebot/settings"),
  ]);
  if (!viewScope.isCurrent()) return;
  const page = [
    "qq-connection",
    "qq-reply",
    "qq-routing",
    "qq-diagnostics",
  ].includes(v3View)
    ? v3View
    : "qq-connection";
  let dirty = false,
    autoTimer = null,
    autoEnabled = false,
    autoSeconds = 30, writing = false, reading = false;
  const dirtyControls = new Set();
  viewScope.onBeforeLeave(() => writing ? { kind: "block", message: "正在保存并核对 QQ 设置，请等待结果。" }
    : dirty ? { kind: "confirm", message: "离开将放弃未保存的 QQ 设置，是否继续？" } : null);
  viewScope.onCleanup(() => { if (autoTimer !== null) clearInterval(autoTimer); autoTimer = null; });
  const captureDrafts = savedGroup => [...dirtyControls].filter(id =>
    !(savedGroup === "account" && id === "qqBotNumber") && !(savedGroup === "network" && id.startsWith("qqWs")))
    .map(id => { const input = byId(id); return { id, value: input.value, checked: input.checked }; });
  const restoreDrafts = drafts => {
    if (!viewScope.isCurrent()) return;
    for (const draft of drafts) {
      const input = byId(draft.id);
      if (!input) continue;
      input.value = draft.value; input.checked = draft.checked; dirtyControls.add(draft.id);
    }
    dirty = dirtyControls.size > 0;
  };
  const lockControls = () => {
    const controls = [...app.querySelectorAll("input,select,textarea,button")].map(input => [input, input.disabled]);
    controls.forEach(([input]) => { input.disabled = true; });
    return () => controls.forEach(([input, disabled]) => { if (input.isConnected) input.disabled = disabled; });
  };
  const splitSemi = (id) =>
    byId(id)
      .value.split(";")
      .map((value) => value.trim())
      .filter(Boolean);
  const splitLines = (id) =>
    byId(id)
      .value.split("\n")
      .map((value) => value.trim())
      .filter(Boolean);
  const currentSettings = () => napcat.settings || {};
  const cloneTargets = (value) =>
    (value || []).map((item) => ({
      target_kind: item.target_kind === "group" ? "group" : "private",
      target_id: String(item.target_id || ""),
      label: String(item.label || ""),
      enabled: item.enabled !== false,
      revision:
        Number.isInteger(Number(item.revision)) && Number(item.revision) > 0
          ? Number(item.revision)
          : 1,
    }));
  let outboundDraft = cloneTargets(currentSettings().outbound_targets);
  const outboundPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  const updateDrafts = () => {
    outboundDraft = cloneTargets(currentSettings().outbound_targets);
  };
  const subsetMatches = (expected, actual) => {
    if (Array.isArray(expected))
      return (
        Array.isArray(actual) &&
        expected.length === actual.length &&
        expected.every((item, index) => subsetMatches(item, actual[index]))
      );
    if (expected && typeof expected === "object")
      return (
        actual &&
        typeof actual === "object" &&
        Object.entries(expected).every(([key, value]) =>
          subsetMatches(value, actual[key]),
        )
      );
    return expected === actual;
  };
  const verifyCandidate = (payload, saved, confirmed) => {
    if (!saved?.settings || !confirmed?.settings)
      throw new Error("保存校验失败：服务端未返回完整设置");
    if (
      !subsetMatches(payload, saved.settings) ||
      !subsetMatches(payload, confirmed.settings)
    )
      throw new Error("保存校验失败：候选设置未按提交内容回读");
    if (String(saved.revision || "") !== String(confirmed.revision || ""))
      throw new Error("保存校验失败：服务端 revision 前后不一致");
  };
  const setStateAfterRender = (id, text, kind = "") => {
    if (!viewScope.isCurrent()) return;
    const state = byId(id);
    if (!state) return;
    state.textContent = text;
    state.className = "status " + kind;
  };
  const saveNapcat = async (payload, stateId, successText) => {
    if (writing || !viewScope.isCurrent()) return;
    const state = byId(stateId);
    const drafts = stateId === "qqAccountState" ? captureDrafts("account") : [];
    const unlock = lockControls();
    writing = true;
    let submitted = false;
    try {
      state.textContent = "正在保存并回读...";
      const saved = await api("/api/napcat/settings", jsonBody(payload));
      submitted = true;
      const confirmed = await api("/api/napcat/settings");
      verifyCandidate(payload, saved, confirmed);
      napcat = confirmed;
      onebot = await api("/api/onebot/settings");
      if (!viewScope.isCurrent()) return;
      updateDrafts();
      render();
      restoreDrafts(drafts);
      setStateAfterRender(
        stateId,
        successText + " revision " + String(confirmed.revision || ""),
        "good",
      );
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      state.textContent =
        (submitted ? "设置已提交，但未能确认最新状态：" : "保存失败：") +
        (error.message || String(error)) +
        "；当前输入仍保留。";
      state.className = "status bad";
    } finally {
      writing = false;
      unlock();
    }
  };
  const saveOnebot = async (
    payload,
    stateId,
    successText,
    expectedTokenConfigured = null,
  ) => {
    if (writing || !viewScope.isCurrent()) return;
    const state = byId(stateId);
    const drafts = captureDrafts("network"), unlock = lockControls();
    writing = true;
    let submitted = false;
    try {
      state.textContent = "正在保存网络设置并回读...";
      const saved = await api("/api/onebot/settings", jsonBody(payload));
      submitted = true;
      const confirmed = await api("/api/onebot/settings");
      const readablePayload = {
        ...payload,
        reverse_websocket: { ...(payload.reverse_websocket || {}) },
      };
      delete readablePayload.reverse_websocket.token;
      verifyCandidate(readablePayload, saved, confirmed);
      if (
        expectedTokenConfigured !== null &&
        !!confirmed.settings?.reverse_websocket?.token_configured !==
          expectedTokenConfigured
      )
        throw new Error("保存校验失败：访问 Token 状态未按提交内容回读");
      onebot = confirmed;
      napcat = await api("/api/napcat/settings");
      if (!viewScope.isCurrent()) return;
      updateDrafts();
      render();
      restoreDrafts(drafts);
      const server = confirmed.onebot_server || {};
      setStateAfterRender(
        stateId,
        successText + "；监听状态 " + String(server.status || "unknown"),
        "good",
      );
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      state.textContent =
        (submitted ? "设置已提交，但未能确认最新状态：" : "保存失败：") +
        (error.message || String(error)) +
        "；当前输入仍保留。";
      state.className = "status bad";
    } finally {
      writing = false;
      unlock();
    }
  };
  const refreshCurrent = async (stateId) => {
    if (!viewScope.isCurrent() || writing || reading) return;
    const state = byId(stateId);
    try {
      if (dirty) {
        state.textContent = "当前有未保存修改，已跳过刷新。";
        return;
      }
      state.textContent = "正在刷新...";
      reading = true;
      const snapshots = await Promise.all([
        api("/api/napcat/settings"),
        api("/api/onebot/settings"),
      ]);
      if (!viewScope.isCurrent()) return;
      if (dirty) { state.textContent = "当前已有未保存修改，刷新结果未覆盖输入。"; return; }
      [napcat, onebot] = snapshots;
      updateDrafts();
      render();
      setStateAfterRender(
        stateId,
        "已回读 " + new Date().toLocaleTimeString(),
        "good",
      );
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      state.textContent = "刷新失败：" + (error.message || String(error));
      state.className = "status bad";
    } finally {
      reading = false;
    }
  };
  const wsHealth = () => onebot.onebot_server || {};
  const statusClass = (status) =>
    status === "healthy" || status === "ready"
      ? "good"
      : status === "failed"
        ? "bad"
        : "warn";
  const statusLabel = (status) =>
    ({
      healthy: "正常",
      ready: "就绪",
      degraded: "降级",
      failed: "异常",
      unavailable: "不可用",
      unknown: "未知",
    })[status] ||
    status ||
    "未知";
  const renderConnection = () => {
    const settings = currentSettings(),
      ws =
        onebot.settings?.reverse_websocket || settings.reverse_websocket || {};
    const health = wsHealth(),
      listener = qqListenerSummary(health),
      tokenConfigured = !!ws.token_configured,
      identity = onebot.login_identity || {};
    return `<div class="v3QQSections"><div class="v3QQSplit"><section class="settings-group"><header class="settings-group-head"><div><h3>QQ 账号配置</h3>
        <p>用于 @ 识别的机器人 QQ 号。</p></div></header><div class="settings-group-body"><div class="settings-field-grid">
          <label class="settings-field"><span>机器人 QQ 号</span><input id="qqBotNumber" inputmode="numeric" aria-describedby="qqSelfIdentityHint" value="${escapeHtml(settings.bot_qq || "")}" placeholder="5 至 20 位 QQ 号"><small id="qqSelfIdentityHint">你可以将 AI 控制的 QQ 号告诉 AI，让它登记自己的 QQ 号；更换 QQ 号后，也请告知 AI 更新。此处不会自动登记到社会关系库。</small></label>
          <div class="settings-field"><span>当前连接的账号</span><strong class="${identity.status === "available" ? "" : "v3MissingValue"}">${escapeHtml(identity.status === "available" ? `${identity.nickname || "未命名"} / ${identity.user_id || "未知账号"}` : "尚未读取")}</strong><small>${escapeHtml(identity.observed_at || identity.error_code || "仅显示 OneBot 返回的账号，不用设置里的 QQ 号代替。")}</small></div>
        </div><div class="settings-actions"><button id="saveQQAccount" type="button">保存账号配置</button><div id="qqAccountState" class="status"></div></div></div></section>
        <section class="settings-group"><header class="settings-group-head"><div><h3>当前连接</h3><p>由 OneBot 返回。</p></div></header><div class="settings-group-body"><div class="summaryGrid">
          <div class="summaryItem"><span>监听状态</span><strong class="statusPill ${statusClass(String(health.status || ""))}">${escapeHtml(listener.statusLabel || statusLabel(health.status))}</strong></div>
          <div class="summaryItem"><span>QQ 客户端</span><strong>${escapeHtml(listener.connectionLabel)}</strong></div>
          <div class="summaryItem"><span>设置的监听地址</span><strong>${escapeHtml(listener.configuredAddress)}</strong></div>
          <div class="summaryItem"><span>实际监听地址</span><strong>${escapeHtml(listener.actualAddress)}</strong></div>
          <div class="summaryItem"><span>已连接客户端</span><strong>${escapeHtml(health.connected_clients ?? 0)}</strong></div>
          <div class="summaryItem"><span>已接收事件</span><strong>${escapeHtml(health.accepted_events ?? 0)}</strong></div>
          <div class="summaryItem"><span>当前运行错误</span><strong>${escapeHtml(health.last_error || "无")}</strong></div>
          <div class="summaryItem"><span>启动时绑定回退原因</span><strong>${escapeHtml(health.bind_fallback_error || "无")}</strong></div>
        </div><div class="settings-actions"><button id="readQQLoginIdentity" class="secondary" type="button">读取登录资料</button><div id="qqIdentityState" class="status"></div></div></div></section></div>
        <section class="settings-group"><header class="settings-group-head"><div><h3>OneBot 监听设置</h3></div></header><div class="settings-group-body"><div class="settings-field-grid">
          <label class="settings-field"><span>监听地址（Host）</span><input id="qqWsHost" value="${escapeHtml(ws.host || "")}"></label>
          <label class="settings-field"><span>端口</span><input id="qqWsPort" type="number" min="1" max="65535" value="${escapeHtml(ws.port ?? "")}"></label>
          <label class="settings-field"><span>连接路径</span><input id="qqWsPath" value="${escapeHtml(ws.path || "")}"></label>
          <label class="settings-field"><span>心跳间隔（毫秒）</span><input id="qqWsHeartbeat" type="number" min="100" step="100" value="${escapeHtml(ws.heartbeat_interval_ms ?? "")}"></label>
          <label class="settings-field"><span>访问 Token</span><input id="qqWsToken" type="password" autocomplete="new-password" value="" placeholder="${tokenConfigured ? "已设置；留空保持不变" : "未启用则留空"}"></label>
        </div><label class="toggleOption"><input id="qqWsClearToken" type="checkbox" ${tokenConfigured ? "" : "disabled"}>清除已保存的 Token</label>
        <div class="settings-actions"><button id="saveQQNetwork" type="button">保存并重启监听</button><div id="qqNetworkState" class="status"></div></div></div></section>
        <div id="qqConnectionState" class="status"></div></div>`;
  };
  const renderReply = () => {
    const settings = currentSettings(),
      reply = settings.reply || {},
      speech = settings.speech || {},
      media = settings.media || {};
    const seg = settings.segmentation || {};
    const method = ["log", "logarithmic"].includes(
      String(seg.interval_method || "").toLowerCase(),
    )
      ? "log"
      : ["none", "off", "disabled"].includes(
            String(seg.interval_method || "").toLowerCase(),
          )
        ? "none"
        : "fixed";
    return `<div class="v3QQSections">
      <section class="settings-group"><header class="settings-group-head"><div><h3>触发与工作状态</h3><p>QQ 对话统一使用北辰中枢（AI）的对话模型。</p></div></header><div class="settings-group-body">
        <div class="settings-field-grid"><label class="settings-field"><span>默认工作状态 ID</span><input id="qqWorkMode" type="number" min="1" value="${escapeHtml(settings.work_mode_id ?? 1)}"></label>
          <label class="settings-field"><span>文本前缀</span><input id="qqTextPrefix" value="${escapeHtml(reply.text_prefix || "")}"></label>
          <label class="settings-field"><span>群随机回复概率</span><input id="qqRandomRate" type="number" min="0" max="1" step="0.01" value="${escapeHtml(reply.group_random_reply_rate ?? 0)}"></label>
          <label class="settings-field"><span>唤醒词 <small>用 ; 分隔</small></span><input id="qqWakeWords" value="${escapeHtml((reply.wake_words || []).join(";"))}"></label>
          <label class="settings-field"><span>群聊触发规则（正则表达式） <small>每行一个</small></span><textarea id="qqRegex">${escapeHtml((reply.group_regex_triggers || []).join("\n"))}</textarea></label></div>
        <div class="toggleGrid"><label class="toggleOption"><input id="qqPrivateReply" type="checkbox" ${reply.private_always_reply ? "checked" : ""}>私聊始终回复</label>
          <label class="toggleOption"><input id="qqGroupMention" type="checkbox" ${reply.group_reply_on_mention ? "checked" : ""}>群聊 @ 机器人时回复</label>
          <label class="toggleOption"><input id="qqIgnoreAtAll" type="checkbox" ${reply.ignore_at_all !== false ? "checked" : ""}>忽略 @全员</label>
          <label class="toggleOption"><input id="qqAtSender" type="checkbox" ${reply.at_sender_on_reply ? "checked" : ""}>回复时 @ 发送人</label>
          <label class="toggleOption"><input id="qqQuoteSender" type="checkbox" ${reply.quote_sender_on_reply ? "checked" : ""}>回复时引用原消息</label></div>
      </div></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>回复格式与媒体</h3></div></header><div class="settings-group-body">
        <div class="toggleGrid"><label class="toggleOption"><input id="qqSttEnabled" type="checkbox" ${speech.stt_enabled ? "checked" : ""}>接收 QQ 语音并转写</label>
          <label class="toggleOption"><input id="qqMemeEnabled" type="checkbox" ${reply.meme_enabled !== false ? "checked" : ""}>可用表情包</label>
          <label class="toggleOption"><input id="qqTtsEnabled" type="checkbox" ${speech.tts_enabled ? "checked" : ""}>回复时生成 QQ 语音</label>
          <label class="toggleOption"><input id="qqTtsDual" type="checkbox" ${speech.tts_dual_output !== false ? "checked" : ""}>同时发送文字与语音</label>
          <label class="toggleOption"><input id="qqSegEnabled" type="checkbox" ${seg.enabled ? "checked" : ""}>启用分段回复</label></div>
        <div class="settings-field-grid"><label class="settings-field"><span>语音缓存目录 <small>每行一个绝对路径</small></span><textarea id="qqRecordRoots">${escapeHtml((speech.record_allowed_roots || []).join("\n"))}</textarea></label>
          <label class="settings-field"><span>图片允许目录 <small>每行一个绝对路径</small></span><textarea id="qqImageRoots">${escapeHtml((media.image_allowed_roots || []).join("\n"))}</textarea></label>
          <label class="settings-field"><span>图片内联上限（字节）</span><input id="qqInlineBytes" type="number" min="1" max="20971520" value="${escapeHtml(media.max_inline_bytes ?? 5242880)}"></label>
          <label class="settings-field"><span>间隔算法</span><select id="qqSegMethod"><option value="fixed" ${method === "fixed" ? "selected" : ""}>固定间隔</option><option value="log" ${method === "log" ? "selected" : ""}>对数间隔</option><option value="none" ${method === "none" ? "selected" : ""}>不等待</option></select></label>
          <label class="settings-field"><span>固定间隔（秒）</span><input id="qqSegInterval" type="number" min="0" step="0.1" value="${escapeHtml(seg.interval_seconds ?? 0.8)}"></label>
          <label class="settings-field"><span>对数底数</span><input id="qqSegBase" type="number" min="1.1" step="0.1" value="${escapeHtml(seg.log_base ?? 2)}"></label>
          <label class="settings-field"><span>最小对数间隔（秒）</span><input id="qqSegMin" type="number" min="0" step="0.1" value="${escapeHtml(seg.min_interval_seconds ?? 0.3)}"></label>
          <label class="settings-field"><span>短段合并目标（字）</span><input id="qqSegThreshold" type="number" min="1" value="${escapeHtml(seg.text_threshold ?? 800)}"></label></div>
      </div></section><div class="settings-actions"><button id="saveQQReply" type="button">保存消息回复规则</button><div id="qqReplyState" class="status"></div></div>
    </div>`;
  };
  const outboundRow = (
    item,
    index,
  ) => `<tr data-revision="${escapeHtml(item.revision || 1)}"><td><select class="qqOutboundKind"><option value="private" ${item.target_kind === "group" ? "" : "selected"}>私聊</option><option value="group" ${item.target_kind === "group" ? "selected" : ""}>群聊</option></select></td>
    <td><input class="qqOutboundId" inputmode="numeric" value="${escapeHtml(item.target_id || "")}" aria-label="目标号码 ${index + 1}"></td>
    <td><input class="qqOutboundLabel" value="${escapeHtml(item.label || "")}" aria-label="目标备注 ${index + 1}"></td>
    <td><label class="toggleOption"><input class="qqOutboundEnabled" type="checkbox" ${item.enabled === false ? "" : "checked"}>启用</label></td>
    <td><button class="danger qqRemoveOutbound" type="button">删除</button></td></tr>`;
  const renderRouting = () => {
    const settings = currentSettings(),
      reply = settings.reply || {},
      whitelist = settings.whitelist || {},
      rate = settings.rate_limit || {},
      safety = settings.content_safety || {};
    return `<div class="v3QQSections">
      <section class="settings-group"><header class="settings-group-head"><div><h3>主动发送对象</h3><p>这份名单只决定北辰中枢（AI）可以主动向谁发送消息，不授予管理员资格。</p></div>
        <div class="settings-group-body"><table class="v3Table"><thead><tr><th>目标类型</th><th>QQ 号或群号</th><th>人工备注</th><th>启用</th><th>操作</th></tr></thead><tbody id="qqOutboundRows"></tbody></table>
        <div id="qqOutboundPager"></div><div class="v3TableActions"><button id="addQQOutbound" class="secondary" type="button">新增目标</button><span>保存前会校验号码、备注和重复目标。</span></div></div></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>访问控制与工作状态覆盖</h3><p>分别设置拒收名单、白名单、速率和内容安全规则，以及指定对象的工作状态。</p></div></header><div class="settings-group-body">
        <div class="settings-field-grid"><label class="settings-field"><span>控制模式</span><select id="qqControlMode"><option value="project" ${settings.control_mode === "project" ? "selected" : ""}>项目范围</option><option value="workspace" ${settings.control_mode === "workspace" ? "selected" : ""}>工作区范围</option><option value="full_system" ${settings.control_mode === "full_system" ? "selected" : ""}>完整系统范围</option></select></label>
          <label class="settings-field"><span>QQ 拒收名单 <small>用 ; 分隔</small></span><input id="qqRefusedIds" value="${escapeHtml((reply.refused_qq_ids || []).join(";"))}"></label>
          <label class="settings-field"><span>白名单 ID <small>用 ; 分隔</small></span><input id="qqWhitelistIds" value="${escapeHtml((whitelist.allowed_ids || []).join(";"))}"></label>
          <label class="settings-field"><span>计数窗口（秒）</span><input id="qqRateWindow" type="number" min="0.1" step="0.1" value="${escapeHtml(rate.window_seconds ?? 30)}"></label>
          <label class="settings-field"><span>窗口最大事件数</span><input id="qqRateMax" type="number" min="1" value="${escapeHtml(rate.max_events ?? 20)}"></label>
          <label class="settings-field"><span>触发后冷却（秒）</span><input id="qqRateCooldown" type="number" min="0" step="0.1" value="${escapeHtml(rate.cooldown_seconds ?? 10)}"></label>
          <label class="settings-field"><span>内容拒绝表达式 <small>每行一个</small></span><textarea id="qqSafetyPatterns">${escapeHtml((safety.keyword_patterns || []).join("\n"))}</textarea></label>
          <label class="settings-field"><span>目标工作状态覆盖 <small>每行：ID=状态ID;说明</small></span><textarea id="qqWorkOverrides">${escapeHtml((settings.work_mode_overrides || []).map((item) => item.target_id + "=" + item.work_mode_id + (item.label ? ";" + item.label : "")).join("\n"))}</textarea></label></div>
        <div class="toggleGrid"><label class="toggleOption"><input id="qqWhitelistEnabled" type="checkbox" ${whitelist.enabled ? "checked" : ""}>启用白名单</label>
          <label class="toggleOption"><input id="qqRateEnabled" type="checkbox" ${rate.enabled !== false ? "checked" : ""}>启用速率限制</label>
          <label class="toggleOption"><input id="qqSafetyEnabled" type="checkbox" ${safety.enabled ? "checked" : ""}>启用关键词正则检测</label></div>
      </div></section><div class="settings-actions"><button id="saveQQRouting" type="button">保存路由（收发与访问）规则</button><div id="qqRoutingState" class="status"></div></div>
    </div>`;
  };
  const renderDiagnostics = () => {
    const health = wsHealth(),
      listener = qqListenerSummary(health),
      settings = currentSettings(),
      speech = napcat.speech_health || {};
    return `<section class="settings-group"><div class="settings-group-body">
      <div class="summaryGrid"><div class="summaryItem"><span>OneBot 监听</span><strong class="statusPill ${statusClass(String(health.status || ""))}">${escapeHtml(listener.statusLabel || statusLabel(health.status))}</strong></div>
        <div class="summaryItem"><span>QQ 客户端</span><strong>${escapeHtml(listener.connectionLabel)}</strong></div>
        <div class="summaryItem"><span>设置的监听地址</span><strong>${escapeHtml(listener.configuredAddress)}</strong></div>
        <div class="summaryItem"><span>实际监听地址</span><strong>${escapeHtml(listener.actualAddress)}</strong></div>
        <div class="summaryItem"><span>已连接客户端</span><strong>${escapeHtml(health.connected_clients ?? 0)}</strong></div>
        <div class="summaryItem"><span>已交付回复</span><strong>${escapeHtml(health.delivered_responses ?? 0)}</strong></div>
        <div class="summaryItem"><span>交付失败</span><strong>${escapeHtml(health.failed_deliveries ?? 0)}</strong></div>
        <div class="summaryItem"><span>语音状态</span><strong class="statusPill ${statusClass(String(speech.status || ""))}">${escapeHtml(statusLabel(speech.status))}</strong></div>
        <div class="summaryItem"><span>角色路由</span><strong>${settings.selected_route_valid ? "可用" : "还不能确认"}</strong></div>
        <div class="summaryItem"><span>可用路由数</span><strong>${escapeHtml((napcat.routes || []).length)}</strong></div>
        <div class="summaryItem"><span>设置 revision</span><strong>${escapeHtml(napcat.revision || "unknown")}</strong></div></div>
      <section class="v3ReadonlyBlock"><strong>当前运行错误</strong><span>${escapeHtml(health.last_error || "当前端口未报告错误。")}</span></section>
      <section class="v3ReadonlyBlock"><strong>启动时绑定回退原因</strong><span>${escapeHtml(health.bind_fallback_error || "无")}</span></section>
      <div id="qqDiagnosticsState" class="status"></div></div></section>`;
  };
  const readOutboundRows = () => {
    const seen = new Set();
    return [...document.querySelectorAll("#qqOutboundRows tr")].map(
      (row, index) => {
        const target_kind = row.querySelector(".qqOutboundKind").value;
        const target_id = row.querySelector(".qqOutboundId").value.trim();
        const label = row.querySelector(".qqOutboundLabel").value.trim();
        if (!/^[1-9][0-9]{4,19}$/.test(target_id))
          throw new Error(`主动目标第 ${index + 1} 项的 QQ 号或群号无效`);
        if (!label) throw new Error(`主动目标第 ${index + 1} 项缺少人工备注`);
        const key = target_kind + ":" + target_id;
        if (seen.has(key))
          throw new Error(`主动目标第 ${index + 1} 项与前项重复`);
        seen.add(key);
        const revision = Number(row.dataset.revision || 1);
        return {
          target_kind,
          target_id,
          label,
          enabled: row.querySelector(".qqOutboundEnabled").checked,
          revision: Number.isInteger(revision) && revision > 0 ? revision : 1,
        };
      },
    );
  };
  const commitOutboundPage = () => {
    const rows = byId("qqOutboundRows");
    if (!rows) return;
    const normalized = normalizePageState(outboundPage, outboundDraft.length);
    const start = (normalized.page - 1) * normalized.pageSize;
    const count = rows.querySelectorAll("tr").length;
    outboundDraft = [
      ...outboundDraft.slice(0, start),
      ...readOutboundRows(),
      ...outboundDraft.slice(start + count),
    ];
  };
  const renderOutboundPage = () => {
    const rows = byId("qqOutboundRows");
    if (!rows) return;
    const normalized = normalizePageState(outboundPage, outboundDraft.length);
    const start = (normalized.page - 1) * normalized.pageSize;
    rows.innerHTML = outboundDraft
      .slice(start, start + normalized.pageSize)
      .map((item, index) => outboundRow(item, start + index))
      .join("");
    rows.querySelectorAll(".qqRemoveOutbound").forEach(
      (button) =>
        (button.onclick = () => {
          commitOutboundPage();
          const index =
            start + [...rows.children].indexOf(button.closest("tr"));
          if (index >= 0) outboundDraft.splice(index, 1);
          dirty = true;
          renderOutboundPage();
        }),
    );
    renderPager(
      byId("qqOutboundPager"),
      outboundPage,
      outboundDraft.length,
      (next) => {
        commitOutboundPage();
        Object.assign(outboundPage, next);
        renderOutboundPage();
      },
      { label: "主动发送对象" },
    );
  };
  const readWorkOverrides = (id) =>
    splitLines(id).map((line, index) => {
      const [mapping, ...labels] = line.split(";");
      const split = mapping.indexOf("=");
      if (split <= 0) throw new Error(`工作状态覆盖第 ${index + 1} 行格式无效`);
      const target_id = mapping.slice(0, split).trim(),
        work_mode_id = Number(mapping.slice(split + 1).trim());
      if (!target_id || !Number.isInteger(work_mode_id) || work_mode_id < 1)
        throw new Error(`工作状态覆盖第 ${index + 1} 行格式无效`);
      return {
        target_id,
        work_mode_id,
        label: labels.join(";").trim() || null,
      };
    });
  const readAbsolutePaths = (id, label) => {
    const values = splitLines(id),
      invalid = values.find(
        (value) =>
          !(
            value.startsWith("/") ||
            value.startsWith("\\\\") ||
            /^[A-Za-z]:[\\\\/]/.test(value)
          ),
      );
    if (invalid) throw new Error(label + "必须是绝对路径：" + invalid);
    return values;
  };
  const bindConnection = () => {
    if (byId("refreshQQConnection"))
      byId("refreshQQConnection").onclick = () =>
        refreshCurrent("qqConnectionState");
    byId("saveQQAccount").onclick = async () => {
      const button = byId("saveQQAccount"),
        state = byId("qqAccountState");
      try {
        const bot_qq = byId("qqBotNumber").value.trim();
        if (bot_qq && !/^[1-9][0-9]{4,19}$/.test(bot_qq))
          throw new Error("机器人 QQ 号必须为 5 至 20 位正整数");
        button.disabled = true;
        await saveNapcat(
          { bot_qq: bot_qq || null },
          "qqAccountState",
          "账号配置已保存并回读",
        );
      } catch (error) {
        state.textContent = "保存失败：" + (error.message || String(error));
        state.className = "status bad";
      } finally {
        if (byId("saveQQAccount")) byId("saveQQAccount").disabled = false;
      }
    };
    byId("readQQLoginIdentity").onclick = async () => {
      if (writing || !viewScope.isCurrent()) return;
      const button = byId("readQQLoginIdentity"),
        state = byId("qqIdentityState");
      const drafts = captureDrafts(), unlock = lockControls();
      writing = true;
      try {
        button.disabled = true;
        state.textContent = "正在向 OneBot 读取登录资料...";
        onebot.login_identity = await api(
          "/api/onebot/login_identity/refresh",
          jsonBody({}),
        );
        if (!viewScope.isCurrent()) return;
        render();
        restoreDrafts(drafts);
        setStateAfterRender(
          "qqIdentityState",
          onebot.login_identity.status === "available"
            ? "已读取真实登录资料"
            : "运行端未返回登录资料",
          onebot.login_identity.status === "available" ? "good" : "warn",
        );
      } catch (error) {
        if (!viewScope.isCurrent()) return;
        state.textContent = error.message || String(error);
      } finally {
        writing = false;
        unlock();
        if (button.isConnected) button.disabled = false;
      }
    };
    byId("saveQQNetwork").onclick = async () => {
      const button = byId("saveQQNetwork"),
        state = byId("qqNetworkState");
      try {
        const host = byId("qqWsHost").value.trim(),
          port = Number(byId("qqWsPort").value),
          pathValue = byId("qqWsPath").value.trim();
        const heartbeat_interval_ms = Number(byId("qqWsHeartbeat").value),
          existing = onebot.settings?.reverse_websocket || {};
        if (!host || /\s/.test(host))
          throw new Error("监听地址（Host）不能为空，也不能包含空白字符");
        if (!Number.isInteger(port) || port < 1 || port > 65535)
          throw new Error("端口必须在 1 至 65535 之间");
        if (!pathValue.startsWith("/") || /[\s?#]/.test(pathValue))
          throw new Error("连接路径必须以 / 开头，且不能包含空白、? 或 #");
        if (
          !Number.isInteger(heartbeat_interval_ms) ||
          heartbeat_interval_ms < 100
        )
          throw new Error("心跳间隔不能小于 100 毫秒");
        const reverse_websocket = {
          host,
          port,
          path: pathValue,
          heartbeat_interval_ms,
          reconnect_interval_ms: Number(existing.reconnect_interval_ms ?? 1000),
        };
        const token = byId("qqWsToken").value,
          clear = byId("qqWsClearToken").checked;
        let tokenExpected = null;
        if (token) {
          reverse_websocket.token = token;
          tokenExpected = true;
        } else if (clear) {
          reverse_websocket.token = null;
          tokenExpected = false;
        }
        button.disabled = true;
        await saveOnebot(
          { reverse_websocket },
          "qqNetworkState",
          "网络设置已保存并回读",
          tokenExpected,
        );
      } catch (error) {
        state.textContent = "保存失败：" + (error.message || String(error));
        state.className = "status bad";
      } finally {
        if (byId("saveQQNetwork")) byId("saveQQNetwork").disabled = false;
      }
    };
  };
  const bindReply = () => {
    const updateSegControls = () => {
      const enabled = byId("qqSegEnabled").checked,
        method = byId("qqSegMethod").value;
      byId("qqSegMethod").disabled = !enabled;
      byId("qqSegInterval").disabled = !enabled || method !== "fixed";
      byId("qqSegBase").disabled = !enabled || method !== "log";
      byId("qqSegMin").disabled = !enabled || method !== "log";
      byId("qqSegThreshold").disabled = !enabled;
    };
    byId("qqSegEnabled").onchange = updateSegControls;
    byId("qqSegMethod").onchange = updateSegControls;
    updateSegControls();
    if (byId("refreshQQReply"))
      byId("refreshQQReply").onclick = () => refreshCurrent("qqReplyState");
    byId("saveQQReply").onclick = async () => {
      const button = byId("saveQQReply"),
        state = byId("qqReplyState");
      try {
        const work_mode_id = Number(byId("qqWorkMode").value),
          randomRate = Number(byId("qqRandomRate").value || 0);
        const interval_seconds = Number(byId("qqSegInterval").value),
          log_base = Number(byId("qqSegBase").value);
        const min_interval_seconds = Number(byId("qqSegMin").value),
          text_threshold = Number(byId("qqSegThreshold").value);
        const max_inline_bytes = Number(byId("qqInlineBytes").value);
        if (!Number.isInteger(work_mode_id) || work_mode_id < 1)
          throw new Error("默认工作状态 ID 必须是正整数");
        if (randomRate < 0 || randomRate > 1)
          throw new Error("群随机回复概率必须在 0 至 1 之间");
        if (
          interval_seconds < 0 ||
          log_base <= 1 ||
          min_interval_seconds < 0 ||
          !Number.isInteger(text_threshold) ||
          text_threshold < 1
        )
          throw new Error("分段回复参数无效");
        if (
          !Number.isInteger(max_inline_bytes) ||
          max_inline_bytes < 1 ||
          max_inline_bytes > 20 * 1024 * 1024
        )
          throw new Error("图片内联上限必须在 1 至 20 MiB 之间");
        const payload = {
          work_mode_id,
          reply: {
            meme_enabled: byId("qqMemeEnabled").checked,
            private_always_reply: byId("qqPrivateReply").checked,
            group_reply_on_mention: byId("qqGroupMention").checked,
            ignore_at_all: byId("qqIgnoreAtAll").checked,
            at_sender_on_reply: byId("qqAtSender").checked,
            quote_sender_on_reply: byId("qqQuoteSender").checked,
            text_prefix: byId("qqTextPrefix").value,
            group_random_reply_rate: randomRate,
            wake_words: splitSemi("qqWakeWords"),
            group_regex_triggers: splitLines("qqRegex"),
          },
          speech: {
            stt_enabled: byId("qqSttEnabled").checked,
            tts_enabled: byId("qqTtsEnabled").checked,
            tts_dual_output: byId("qqTtsDual").checked,
            record_allowed_roots: readAbsolutePaths(
              "qqRecordRoots",
              "语音缓存目录",
            ),
          },
          media: {
            image_allowed_roots: readAbsolutePaths(
              "qqImageRoots",
              "图片允许目录",
            ),
            max_inline_bytes,
          },
          segmentation: {
            enabled: byId("qqSegEnabled").checked,
            interval_method: byId("qqSegMethod").value,
            interval_seconds,
            log_base,
            min_interval_seconds,
            text_threshold,
          },
        };
        button.disabled = true;
        await saveNapcat(payload, "qqReplyState", "消息回复规则已保存并回读");
      } catch (error) {
        state.textContent = "保存失败：" + (error.message || String(error));
        state.className = "status bad";
      } finally {
        if (byId("saveQQReply")) byId("saveQQReply").disabled = false;
      }
    };
  };
  const bindRouting = () => {
    if (byId("refreshQQRouting"))
      byId("refreshQQRouting").onclick = () => refreshCurrent("qqRoutingState");
    byId("addQQOutbound").onclick = () => {
      commitOutboundPage();
      outboundDraft.push({
        target_kind: "private",
        target_id: "",
        label: "",
        enabled: true,
        revision: 1,
      });
      dirty = true;
      outboundPage.page = Math.ceil(
        outboundDraft.length / outboundPage.pageSize,
      );
      renderOutboundPage();
      byId("qqOutboundRows")
        .lastElementChild?.querySelector(".qqOutboundId")
        ?.focus();
    };
    renderOutboundPage();
    byId("saveQQRouting").onclick = async () => {
      const button = byId("saveQQRouting"),
        state = byId("qqRoutingState");
      try {
        const window_seconds = Number(byId("qqRateWindow").value),
          max_events = Number(byId("qqRateMax").value),
          cooldown_seconds = Number(byId("qqRateCooldown").value);
        if (
          window_seconds <= 0 ||
          !Number.isInteger(max_events) ||
          max_events < 1 ||
          cooldown_seconds < 0
        )
          throw new Error("速率限制参数无效");
        commitOutboundPage();
        const outboundKeys = new Set();
        outboundDraft.forEach((item, index) => {
          const key = item.target_kind + ":" + item.target_id;
          if (outboundKeys.has(key))
            throw new Error(`主动目标第 ${index + 1} 项与前项重复`);
          outboundKeys.add(key);
        });
        const payload = {
          control_mode: byId("qqControlMode").value,
          outbound_targets: outboundDraft,
          reply: { refused_qq_ids: splitSemi("qqRefusedIds") },
          whitelist: {
            enabled: byId("qqWhitelistEnabled").checked,
            allowed_ids: splitSemi("qqWhitelistIds"),
          },
          rate_limit: {
            enabled: byId("qqRateEnabled").checked,
            window_seconds,
            max_events,
            cooldown_seconds,
          },
          content_safety: {
            enabled: byId("qqSafetyEnabled").checked,
            keyword_patterns: splitLines("qqSafetyPatterns"),
          },
          work_mode_overrides: readWorkOverrides("qqWorkOverrides"),
        };
        button.disabled = true;
        await saveNapcat(payload, "qqRoutingState", "路由（收发与访问）规则已保存，并已重新读取确认");
      } catch (error) {
        state.textContent = "保存失败：" + (error.message || String(error));
        state.className = "status bad";
      } finally {
        if (byId("saveQQRouting")) byId("saveQQRouting").disabled = false;
      }
    };
  };
  const render = () => {
    if (!viewScope.isCurrent()) return;
    if (autoTimer !== null) clearInterval(autoTimer);
    autoTimer = null;
    dirty = false;
    dirtyControls.clear();
    const health = wsHealth(),
      listener = qqListenerSummary(health);
    const content =
      page === "qq-connection"
        ? renderConnection()
        : page === "qq-reply"
          ? renderReply()
          : page === "qq-routing"
            ? renderRouting()
            : renderDiagnostics();
    app.innerHTML = `<div class="pageShell v3QQPage"><header class="settings-page-actions">
      ${refreshToolbarMarkup()}<span class="statusPill ${statusClass(String(health.status || ""))}">${escapeHtml(listener.statusLabel || statusLabel(health.status))}</span></header>${content}</div>`;
    if (page === "qq-connection") bindConnection();
    else if (page === "qq-reply") bindReply();
    else if (page === "qq-routing") bindRouting();
    else if (byId("refreshQQDiagnostics"))
      byId("refreshQQDiagnostics").onclick = () =>
        refreshCurrent("qqDiagnosticsState");
    const stateId = {
      "qq-connection": "qqConnectionState",
      "qq-reply": "qqReplyState",
      "qq-routing": "qqRoutingState",
      "qq-diagnostics": "qqDiagnosticsState",
    }[page];
    const refresh = () => refreshCurrent(stateId);
    const toolbar = app.querySelector(".v3RefreshToolbar");
    toolbar.querySelector("[data-auto-refresh]").checked = autoEnabled;
    toolbar.querySelector("[data-refresh-seconds]").value = String(autoSeconds);
    toolbar.querySelector("[data-refresh-now]").onclick = refresh;
    const configureAuto = () => {
      if (autoTimer !== null) clearInterval(autoTimer);
      autoTimer = null;
      const enabled = toolbar.querySelector("[data-auto-refresh]").checked;
      const seconds = Number(
        toolbar.querySelector("[data-refresh-seconds]").value,
      );
      autoEnabled = enabled;
      autoSeconds = seconds;
      if (!enabled) return;
      if (!Number.isFinite(seconds) || seconds < 5) {
        toolbar.querySelector("[data-auto-refresh]").checked = false;
        toolbar.querySelector("[data-refresh-state]").textContent =
          "刷新间隔至少 5 秒";
        return;
      }
      autoTimer = setInterval(refresh, seconds * 1000);
    };
    toolbar.querySelector("[data-auto-refresh]").onchange = configureAuto;
    toolbar.querySelector("[data-refresh-seconds]").onchange = configureAuto;
    if (autoEnabled) configureAuto();
    app
      .querySelectorAll(
        "input:not([data-auto-refresh]):not([data-refresh-seconds]),textarea,select:not([data-page-size])",
      )
      .forEach((control) =>
        control.addEventListener(
          "input",
          () => {
            dirty = true;
            if (control.id) dirtyControls.add(control.id);
          },
          { once: true },
        ),
      );
    mountV3PageFrame();
  };
  render();
}
