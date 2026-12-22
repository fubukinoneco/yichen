async function loadModule01RuntimeSettings(host = app, isCurrent = () => true) {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  const parentIsCurrent = isCurrent;
  isCurrent = () => viewScope.isCurrent() && parentIsCurrent();
  let savingCount = 0;
  const dirtyGroups = new Set();
  viewScope.onBeforeLeave(() => savingCount ? { kind: "block", message: "正在保存并核对运行设置，请等待结果后再离开。" }
    : dirtyGroups.size ? { kind: "confirm", message: "离开将放弃未保存的运行设置，是否继续？" } : null);
  let value = await api("/api/module01/settings");
  if (!isCurrent()) return;
  const render = () => {
    if (!isCurrent()) return;
    const model = value.personality_model || {},
      context = value.context_limits || {};
    const soft = value.soft_budget || {},
      emergency = value.emergency_boundaries || {};
    const binding = model.binding || {},
      routes = model.routes || [];
    const dimensions = [
      "model_invocations",
      "model_input_tokens",
      "model_output_tokens",
      "tool_calls",
      "tool_active_milliseconds",
      "active_milliseconds",
      "retries",
      "proactive_contacts",
    ];
    const dimensionLabels = {
      model_invocations: "模型调用（次）",
      model_input_tokens: "模型输入（token）",
      model_output_tokens: "模型输出（token）",
      tool_calls: "工具调用（次）",
      tool_active_milliseconds: "工具活跃时长（毫秒）",
      active_milliseconds: "活跃时长（毫秒）",
      retries: "重试（次）",
      proactive_contacts: "主动联系（次）",
    };
    const routeOptions = routes
      .map(
        (route) =>
          `<option value="${escapeHtml(routeValue(route))}" ${
            route.channel_id === binding.channel_id &&
            route.model_id === binding.model_id
              ? "selected"
              : ""
          } ${
            route.credential_ready === false ? "disabled" : ""
          }>${escapeHtml(route.channel_id + " / " + route.model_id)}${
            route.selectable ? "" : " · 保存时启用"
          }</option>`,
      )
      .join("");
    const budgetRows = dimensions
      .map(
        (key) => `<tr><td id="budgetDimension_${escapeHtml(key)}">${escapeHtml(dimensionLabels[key])}</td>
      <td><input id="initial_${escapeHtml(key)}" aria-labelledby="budgetDimension_${escapeHtml(key)} budgetInitialColumn" type="number" min="0" step="1" value="${escapeHtml((soft.initial || {})[key] ?? 0)}"></td>
      <td><input id="renewal_${escapeHtml(key)}" aria-labelledby="budgetDimension_${escapeHtml(key)} budgetRenewalColumn" type="number" min="0" step="1" value="${escapeHtml((soft.renewal || {})[key] ?? 0)}"></td>
      <td><input id="hard_${escapeHtml(key)}" aria-labelledby="budgetDimension_${escapeHtml(key)} budgetHardColumn" type="number" min="0" step="1" placeholder="未设置" value="${escapeHtml((emergency.default_hard_limits || {})[key] ?? "")}"></td></tr>`,
      )
      .join("");
    host.innerHTML = `<div class="hubSettingsForm module01RuntimeForm"><header class="settings-page-actions"></header>
      <section class="settings-group"><header class="settings-group-head"><div><h3>北辰中枢（AI）对话模型</h3><p>QQ 等渠道不单独选择这个对话模型。</p></div></header>
        <div class="settings-field-grid"><label class="settings-field"><span>对话模型</span><select id="module01Model">${routeOptions}</select></label>
        <label class="settings-field"><span>同时运行的任务上限</span><input id="module01Concurrency" type="number" value="1" readonly disabled><small>北辰中枢（AI）目前一次只能运行一个任务，暂不支持调整。</small></label></div>
        <div class="runtimeMetricGrid"><div class="runtimeMetric"><span>并行运行</span><strong>暂不支持</strong></div>
          <div class="runtimeMetric"><span>服务连接最高限额</span><strong>${escapeHtml(model.channel_hard_limit ?? "-")}</strong></div>
          <div class="runtimeMetric"><span>实际生效上限</span><strong>${escapeHtml(model.effective_concurrency ?? 1)}</strong></div></div>
        <p class="mini">同时运行的任务上限固定为 1 · generation ${escapeHtml(
          model.generation ?? "-",
        )} · revision ${escapeHtml(model.revision ?? 0)}</p>
        <footer class="settings-savebar"><button id="saveModule01Model">保存对话模型</button><div id="module01ModelState" class="status"></div></footer></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>上下文上限</h3><p>当前实际使用的上下文限制。</p></div></header>
        <div class="settings-field-grid">
          <label class="settings-field"><span>总 token 上限</span><input id="runtimeMaxContext" type="number" min="2048" step="1" value="${escapeHtml(context.max_context_tokens ?? "")}"></label>
          <label class="settings-field"><span>单次模型输出上限（token）</span><input id="runtimeMaxModelOutput" type="number" min="1" max="32000" step="1" required value="${escapeHtml(context.max_model_output_tokens ?? "")}"></label>
          <label class="settings-field"><span>输出预留 token</span><input id="runtimeReservedOutput" type="number" min="256" step="1" value="${escapeHtml(context.reserved_output_tokens ?? "")}"></label>
          <label class="settings-field"><span>转录最大字节数</span><input id="runtimeTranscriptBytes" type="number" min="1024" step="1" value="${escapeHtml(context.max_transcript_bytes ?? "")}"></label>
          <label class="settings-field"><span>压缩目标比例</span><input id="runtimeCompactionRatio" type="number" min="0.251" max="0.999" step="0.01" value="${escapeHtml(context.compaction_target_ratio ?? "")}"></label>
        </div><p class="mini">最大输入 <span id="runtimeMaxInput">${escapeHtml(context.max_input_tokens ?? "-")}</span> token</p></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>对话调试</h3></div></header>
        <label class="toggleOption"><input id="runtimeCotEnabled" type="checkbox" ${value.conversation_debug?.cot_enabled === true ? "checked" : ""}>加载 COT 调试项</label>
        <footer class="settings-savebar"><button id="saveConversationDebug">保存调试设置</button><div id="conversationDebugState" class="status"></div></footer></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>软预算与追加额度</h3><p>额度以调用次数、Token 或用时计，不代表价格。</p></div></header>
        <div class="settings-table-scroll"><table class="budgetTable"><thead><tr><th>维度</th><th id="budgetInitialColumn" scope="col">初始额度</th><th id="budgetRenewalColumn" scope="col">每次追加额度</th><th id="budgetHardColumn" scope="col">默认最高限额</th></tr></thead>
        <tbody>${budgetRows}</tbody></table></div>
        <label class="settings-field"><span>无进展复核窗口</span><input id="runtimeNoProgressWindows" type="number" min="1" step="1" value="${escapeHtml(soft.no_progress_review_windows ?? "")}"></label></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>自动停止与复核条件</h3><p>设置运行时限、连续失败次数和复核等待时间。</p></div></header>
        <div class="settings-field-grid">
          <label class="settings-field"><span>单次运行最长秒数</span><input id="runtimeMaxActive" type="number" min="0.001" step="1" value="${escapeHtml(emergency.max_active_seconds ?? "")}"></label>
          <label class="settings-field"><span>交互等待秒数</span><input id="runtimeInteractionTimeout" type="number" min="0.001" step="1" value="${escapeHtml(emergency.interaction_timeout_seconds ?? "")}"></label>
          <label class="settings-field"><span>连续工具失败批次</span><input id="runtimeFailedBatches" type="number" min="1" step="1" value="${escapeHtml(emergency.max_consecutive_failed_tool_batches ?? "")}"></label>
          <label class="settings-field"><span>崩溃熔断次数</span><input id="runtimeCrashFuse" type="number" min="1" step="1" value="${escapeHtml(emergency.crash_loop_fuse_count ?? "")}"></label>
          <label class="settings-field"><span>默认复核等待时间（毫秒）</span><input id="runtimeWaitReview" type="number" min="1000" step="1" placeholder="不自动复核" value="${escapeHtml(emergency.default_wait_review_milliseconds ?? "")}"></label>
        </div></section>
      <div class="readonlyNotice">策略版本 <span id="module01RuntimeRevision">${escapeHtml(value.revision ?? 0)}</span>。任务到达下一个可安全切换的步骤后生效。新额度只用于之后的授权和追加，已分配和预留的额度不变。</div>
      <footer class="settings-savebar"><button id="saveModule01Runtime">保存运行策略</button><div id="module01RuntimeState" class="status"></div></footer>
      <section id="xingshiMigrationSettings" class="settings-group xingshiMigrationSettings" aria-labelledby="xingshiMigrationTitle">
        <header><h3 id="xingshiMigrationTitle">加密备份与修补</h3></header>
        <div class="settings-savebar"><button id="xingshiMigrationExport" type="button">准备加密备份</button>
          <button id="xingshiMigrationImport" type="button">解密并查看参考备份</button>
          <button id="xingshiMigrationRefresh" class="secondary" type="button">刷新状态</button>
          <button id="xingshiMigrationSave" class="secondary" type="button" hidden>另存加密备份</button></div>
        <div id="xingshiMigrationState" class="status" role="status" aria-live="polite"></div>
        <div class="settings-field-grid"><label class="settings-field"><span>已打开的参考备份</span><select id="xingshiMigrationReference"><option value="">请选择</option></select></label>
          <div class="settings-savebar"><button id="xingshiMigrationClose" class="secondary" type="button" disabled>关闭参考备份</button></div>
          <label class="settings-field"><span>修补提案</span><select id="xingshiMigrationProposalSelect"><option value="">请选择</option></select></label>
          <div class="settings-savebar"><button id="xingshiMigrationReview" class="secondary" type="button" disabled>查看修补内容</button></div></div>
        <div id="xingshiMigrationProposalState" class="status" role="status" aria-live="polite"></div>
        <pre id="xingshiMigrationCandidate" class="settingsLargeText" style="white-space:pre-wrap;overflow-wrap:anywhere;max-height:24rem;overflow:auto"></pre>
        <div id="xingshiMigrationConfirmation" hidden>
          <label class="toggleOption"><input id="xingshiMigrationScopeConfirmed" type="checkbox">已核对修补目标、参考备份来源及修改差异</label>
          <div class="settings-savebar"><button id="xingshiMigrationConfirm" type="button" disabled>确认此项修补</button></div>
        </div></section></div>`;
    bindXingshiMigrationSettings(host, isCurrent);
    host.querySelectorAll("input,select").forEach(control => {
      if (control.id?.startsWith("xingshiMigration")) return;
      control.addEventListener?.("input", () => dirtyGroups.add(control.id === "module01Model" ? "model" : control.id === "runtimeCotEnabled" ? "debug" : "runtime"));
    });
    const runtimeInputValues = () => {
      const context = value.context_limits || {}, soft = value.soft_budget || {},
        emergency = value.emergency_boundaries || {};
      const inputs = {
        runtimeMaxContext: context.max_context_tokens,
        runtimeMaxModelOutput: context.max_model_output_tokens,
        runtimeReservedOutput: context.reserved_output_tokens,
        runtimeTranscriptBytes: context.max_transcript_bytes,
        runtimeCompactionRatio: context.compaction_target_ratio,
        runtimeNoProgressWindows: soft.no_progress_review_windows,
        runtimeMaxActive: emergency.max_active_seconds,
        runtimeInteractionTimeout: emergency.interaction_timeout_seconds,
        runtimeFailedBatches: emergency.max_consecutive_failed_tool_batches,
        runtimeCrashFuse: emergency.crash_loop_fuse_count,
        runtimeWaitReview: emergency.default_wait_review_milliseconds,
      };
      dimensions.forEach(key => {
        inputs["initial_" + key] = soft.initial?.[key] ?? 0;
        inputs["renewal_" + key] = soft.renewal?.[key] ?? 0;
        inputs["hard_" + key] = emergency.default_hard_limits?.[key];
      });
      return inputs;
    };
    const updatePolicyReadback = () => {
      byId("module01RuntimeRevision").textContent = String(value.revision ?? 0);
      byId("runtimeMaxInput").textContent = String(value.context_limits?.max_input_tokens ?? "-");
    };
    byId("saveModule01Model").onclick = async () => {
      if (savingCount || !isCurrent()) return;
      const button = byId("saveModule01Model"),
        stateHost = byId("module01ModelState");
      try {
        const selected = parseRouteValue(byId("module01Model").value);
        const concurrency = 1;
        button.disabled = true;
        savingCount++;
        stateHost.textContent = "正在读取对话模型的最新状态…";
        const previous = value.personality_model || {};
        const refreshed = await api("/api/module01/settings");
        if (!isCurrent()) return;
        value.personality_model = refreshed.personality_model;
        const expected_revision = personalityModelSaveRevision(
          value.personality_model || {},
          previous,
        );
        stateHost.textContent = "正在保存对话模型…";
        const result = await api(
          "/api/module01/settings",
          jsonBody({
            action: "update_personality_runtime",
            expected_revision,
            personality_model: {
              channel_id: selected[0],
              model_id: selected[1],
              user_max_concurrency: concurrency,
            },
          }),
        );
        if (!isCurrent()) return;
        value = result.settings;
        dirtyGroups.delete("model");
        render();
        byId("module01ModelState").textContent =
          "已保存 · receipt " + result.receipt.receipt_id;
      } catch (error) {
        if (isCurrent()) stateHost.textContent = error.message;
      } finally {
        savingCount = Math.max(0, savingCount - 1);
        if (isCurrent() && button.isConnected) button.disabled = false;
      }
    };
    const debugButton = byId("saveConversationDebug"),
      debugState = byId("conversationDebugState"), cotInput = byId("runtimeCotEnabled");
    const debugCurrent = () => isCurrent() && debugButton.isConnected;
    debugButton.onclick = async () => {
      if (!debugCurrent() || debugButton.disabled || savingCount) return;
      const button = debugButton, stateHost = debugState;
      const cot_enabled = cotInput.checked;
      try {
        button.disabled = true;
        savingCount++;
        stateHost.textContent = "正在保存调试设置...";
        const result = await api(
          "/api/module01/settings",
          jsonBody({
            action: "update_runtime_policy",
            expected_revision: value.revision,
            conversation_debug: { cot_enabled },
          }),
        );
        if (!debugCurrent()) return;
        value = result.settings;
        if (cotInput.checked === cot_enabled)
          cotInput.checked = value.conversation_debug?.cot_enabled === true;
        if (cotInput.checked === value.conversation_debug?.cot_enabled) dirtyGroups.delete("debug");
        updatePolicyReadback();
        stateHost.textContent =
          "已保存 · receipt " + result.receipt.receipt_id;
      } catch (error) {
        if (debugCurrent()) {
          stateHost.textContent = error.message;
          if (String(error.message).includes("module01 runtime settings revision conflict")) {
            stateHost.textContent = error.message + "；设置已变化，当前输入仍保留。";
            try {
              const refreshed = await api("/api/module01/settings");
              if (!debugCurrent()) return;
              value = refreshed;
              updatePolicyReadback();
              stateHost.textContent += "已读取最新状态，请核对后再保存。";
            } catch (readError) {
              if (debugCurrent()) stateHost.textContent += "最新状态读取失败：" + readError.message;
            }
          }
        }
      } finally {
        savingCount = Math.max(0, savingCount - 1);
        if (debugCurrent()) button.disabled = false;
      }
    };
    const runtimeButton = byId("saveModule01Runtime"),
      runtimeState = byId("module01RuntimeState");
    const runtimeCurrent = () => isCurrent() && runtimeButton.isConnected;
    runtimeButton.onclick = async () => {
      if (!runtimeCurrent() || runtimeButton.disabled || savingCount) return;
      const button = runtimeButton, stateHost = runtimeState;
      const integer = (id) => {
        const result = Number(byId(id).value);
        if (!Number.isInteger(result))
          throw new Error("预算与计数边界必须为整数");
        return result;
      };
      try {
        const submittedInputs = Object.fromEntries(Object.keys(runtimeInputValues())
          .map(id => [id, byId(id).value]));
        const outputLimit = integer("runtimeMaxModelOutput");
        if (outputLimit < 1 || outputLimit > 32000)
          throw new Error("单次模型输出上限必须在 1 至 32000 token 之间");
        const initial = {},
          renewal = {},
          hard = {};
        dimensions.forEach((key) => {
          initial[key] = integer("initial_" + key);
          renewal[key] = integer("renewal_" + key);
          const raw = byId("hard_" + key).value.trim();
          if (raw !== "") hard[key] = integer("hard_" + key);
        });
        const waitRaw = byId("runtimeWaitReview").value.trim();
        button.disabled = true;
        savingCount++;
        stateHost.textContent = "正在保存运行策略...";
        const result = await api(
          "/api/module01/settings",
          jsonBody({
            action: "update_runtime_policy",
            expected_revision: Number(value.revision ?? 0),
            context_limits: {
              max_context_tokens: integer("runtimeMaxContext"),
              max_model_output_tokens: outputLimit,
              reserved_output_tokens: integer("runtimeReservedOutput"),
              max_transcript_bytes: integer("runtimeTranscriptBytes"),
              compaction_target_ratio: Number(
                byId("runtimeCompactionRatio").value,
              ),
            },
            soft_budget: {
              initial,
              renewal,
              no_progress_review_windows: integer("runtimeNoProgressWindows"),
            },
            emergency_boundaries: {
              max_active_seconds: Number(byId("runtimeMaxActive").value),
              interaction_timeout_seconds: Number(
                byId("runtimeInteractionTimeout").value,
              ),
              max_consecutive_failed_tool_batches: integer(
                "runtimeFailedBatches",
              ),
              crash_loop_fuse_count: integer("runtimeCrashFuse"),
              default_hard_limits: hard,
              default_wait_review_milliseconds:
                waitRaw === "" ? null : integer("runtimeWaitReview"),
            },
          }),
        );
        if (!runtimeCurrent()) return;
        value = result.settings;
        // Only this group's unchanged submitted controls accept the authoritative readback.
        Object.entries(runtimeInputValues()).forEach(([id, confirmed]) => {
          const input = byId(id);
          if (input.value === submittedInputs[id]) input.value = String(confirmed ?? "");
        });
        if (Object.entries(runtimeInputValues()).every(([id, confirmed]) => byId(id).value === String(confirmed ?? ""))) dirtyGroups.delete("runtime");
        updatePolicyReadback();
        stateHost.textContent =
          "已保存策略版本 " + result.receipt.actual_revision;
      } catch (error) {
        if (runtimeCurrent()) stateHost.textContent = error.message;
      } finally {
        savingCount = Math.max(0, savingCount - 1);
        if (runtimeCurrent()) button.disabled = false;
      }
    };
    if (typeof v3View !== "undefined" && v3View === "persona-runtime") {
      byId("saveModule01Model")?.closest(".settings-group")?.remove();
    }
  };
  render();
}
