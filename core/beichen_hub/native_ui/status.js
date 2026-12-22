async function loadModule01Activity(host = app, isCurrent = () => true) {
  const value = await api("/api/module01/activity");
  if (!isCurrent()) return;
  const stageLabels = Object.fromEntries(
    (value.stages || []).map((item) => [item.id, item.label]),
  );
  const runs = value.runs || [],
    timeline = value.timeline || [],
    runtime = value.runtime || {};
  const stages = (value.stages || [])
    .map(
      (item) => `<article class="activityStage">
    <strong>${escapeHtml(item.label)}</strong><b>${escapeHtml(item.count ?? 0)}</b>
    <small>${escapeHtml(item.count_scope === "global" ? "全局当前值" : "近期关联样本")} · ${escapeHtml(item.detail)}</small></article>`,
    )
    .join("");
  const runRows = runs
    .map(
      (item) => `<tr><td><strong>${escapeHtml(item.run_id)}</strong>
    <div class="mini">rev ${escapeHtml(item.revision)} · ${escapeHtml(item.updated_at)}</div></td>
    <td><span class="stageTag">${escapeHtml(stageLabels[item.stage] || item.stage)}</span></td>
    <td>${escapeHtml(item.status)}${item.phase ? `<div class="mini">${escapeHtml(item.phase)}</div>` : ""}</td>
    <td>${
      item.information
        ? `${escapeHtml(item.information.status)}<div class="mini">M01 ${escapeHtml(
            item.information.journal_sequence ?? "尚无回执",
          )}</div>`
        : "尚无信息主控投影"
    }</td>
    <td>${
      item.waiting
        ? `${escapeHtml(item.waiting.kind)}<div class="mini">${escapeHtml(
            item.waiting.subject || item.waiting.interaction_id,
          )}</div>`
        : "-"
    }</td>
    <td>${
      item.deliveries.length
        ? item.deliveries
            .map(
              (delivery) =>
                `${escapeHtml(delivery.status)}${
                  delivery.sent_at
                    ? `<div class="mini">${escapeHtml(delivery.sent_at)}</div>`
                    : ""
                }`,
            )
            .join("")
        : "-"
    }</td></tr>`,
    )
    .join("");
  const timelineRows = timeline
    .map(
      (item) => `<tr><td>${escapeHtml(item.occurred_at || "未记录")}</td>
    <td><span class="stageTag">${escapeHtml(stageLabels[item.stage] || item.stage)}</span></td>
    <td><strong>${escapeHtml(item.name)}</strong><div class="mini">${escapeHtml(item.source_component)}</div></td>
    <td>${escapeHtml(item.run_id || "-")}</td><td>${escapeHtml(item.invocation_id || item.tool_call_id || "-")}</td></tr>`,
    )
    .join("");
  const limitations = [
    ...(value.limitations || []),
    ...(value.projection_gaps || []),
  ];
  host.innerHTML = `<div class="settingsPageHeader"><div><h2>任务与运行状态</h2>
    <p>这里只显示运行记录。已排队不代表北辰中枢（AI）已接收，模型有输出也不代表已成功发送。</p></div>
    <button id="refreshModule01Activity" class="secondary">刷新</button></div>
    <div class="runtimeMetricGrid"><div class="runtimeMetric"><span>运行状态</span><strong>${escapeHtml(
      runtime.status || runtime.lifecycle_status || "暂未收到状态",
    )}</strong></div>
      <div class="runtimeMetric"><span>活动 / 等待</span><strong>${escapeHtml(runtime.active_runs ?? 0)} / ${escapeHtml(
        runtime.waiting_runs ?? 0,
      )}</strong></div>
      <div class="runtimeMetric"><span>运行 generation</span><strong>${escapeHtml(runtime.generation ?? "-")}</strong></div></div>
    <div class="activityStageGrid">${stages}</div>
    <section class="activitySection"><header><div><h3>关联运行</h3><p>明细逐项向 Runtime 与信息主控查询，不从页面状态推断。</p></div></header>
      <div class="tableScroll"><table class="activityTable"><thead><tr><th>Run</th><th>阶段</th><th>运行</th><th>标准化 / M01</th><th>等待</th><th>输出</th></tr></thead>
      <tbody>${runRows || '<tr><td colspan="6">当前没有可关联的近期运行。</td></tr>'}</tbody></table></div></section>
    <section class="activitySection"><header><div><h3>最近阶段事实</h3><p>仅显示权限过滤后的标识与阶段，不显示跨渠道正文或密钥。</p></div></header>
      <div class="tableScroll"><table class="activityTable"><thead><tr><th>时间</th><th>阶段</th><th>事件</th><th>Run</th><th>调用 / 工具</th></tr></thead>
      <tbody>${timelineRows || '<tr><td colspan="5">暂无近期阶段记录。</td></tr>'}</tbody></table></div></section>
    ${
      limitations.length
        ? `<details class="settingsFormGroup"><summary>投影限制与后端 TODO</summary><pre>${escapeHtml(
            JSON.stringify(limitations, null, 2),
          )}</pre></details>`
        : ""
    }`;
  byId("refreshModule01Activity").onclick = async () => {
    const button = byId("refreshModule01Activity");
    try {
      button.disabled = true;
      await loadModule01Activity(host, isCurrent);
    } catch (error) {
      if (isCurrent())
        host.innerHTML =
          '<div class="message error">' + escapeHtml(error.message) + "</div>";
    } finally {
      if (isCurrent() && byId("refreshModule01Activity"))
        byId("refreshModule01Activity").disabled = false;
    }
  };
}
const loadHubStatus = loadModule01Activity;

function statusSelectedModelLabel(roles) {
  const selected = roles.selected;
  if (
    !selected ||
    typeof selected.channel_id !== "string" ||
    !selected.channel_id ||
    typeof selected.model_id !== "string" ||
    !selected.model_id
  ) {
    return "未绑定";
  }
  const route = Array.isArray(roles.routes)
    ? roles.routes.find(
        (item) =>
          item?.channel_id === selected.channel_id &&
          item?.model_id === selected.model_id,
      )
    : null;
  return typeof route?.provider_id === "string" && route.provider_id
    ? routeLabel(route)
    : `${selected.channel_id} / ${selected.model_id}`;
}

async function loadStatusOverview() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true };
  const includeDesktopMode = embedded && window.parent !== window;
  const healthUrl = includeDesktopMode ? "/api/health?include_desktop_work_mode=true" : "/api/health";
  const sources = {
    health: { label: "核心健康", read: () => api(healthUrl) },
    model: { label: "模型设置", read: () => api("/api/settings") },
    onebot: { label: "QQ 连接", read: () => api("/api/onebot/settings") },
  };
  const active = Object.values(sources);
  let lastReadAt = "", running = null;
  const fact = (key, value) => {
    const source = sources[key];
    return source.value != null ? value : source.pending ? "读取中…" : "暂未收到状态";
  };
  const overviewCards = () => {
    const health = sources.health.value || {},
      roles = sources.model.value || {},
      onebot = sources.onebot.value?.onebot_server;
    const hub = health.hub || {},
      frontend = health.frontend || {},
      componentHealth = hub.component_health || {};
    return [
      [
        "常规状态",
        [
          ["名称", assistantName],
          ["当前工作状态", includeDesktopMode ? fact("health", statusWorkModeLabel(health.desktop_work_mode) ?? "暂未收到状态") : "暂未收到状态"],
          ["运行状态", fact("health", hub.status || hub.lifecycle_status || "暂未收到状态")],
          ["运行 generation", fact("health", hub.generation ?? "未报告")],
        ],
      ],
      [
        "模型信息",
        [
          ["默认模型", fact("model", statusSelectedModelLabel(roles))],
          ["视觉", fact("model", statusModelRoleState(roles.roles?.vision))],
          ["语音识别", fact("model", statusModelRoleState(roles.roles?.stt))],
          ["语音合成", fact("model", statusModelRoleState(roles.roles?.tts))],
        ],
      ],
      [
        "连接状态",
        [
          ["易辰框架", "暂未收到状态"],
          ["北辰中枢", fact("health", hub.status || "暂未收到状态")],
          ["管理界面", fact("health", frontend.status || "暂未收到状态")],
          ["QQ / OneBot", fact("onebot", onebot?.status || "暂未收到状态")],
          ["QQ 已连接客户端", fact("onebot", onebot?.connected_clients ?? "未报告")],
          ["最近连接错误", fact("onebot", onebot ? onebot.last_error || "无" : "未报告")],
        ],
      ],
      [
        "核心健康",
        [
          ["运行核心", fact("health", hub.status || "暂未收到状态")],
          [v3Sections.forge.label, fact("model", roles.selected ? "已选择模型" : "未选择模型")],
          [v3Sections.sequence.label, fact("health", statusSequenceHealth(componentHealth))],
          [v3Sections.xingshi.label, fact("health", statusComponentHealth(componentHealth, "xingshi_graph"))],
          ["自动任务", fact("health", statusComponentHealth(componentHealth, "schedule_event_source"))],
        ],
      ],
      [
        "运行摘要",
        [
          ["当前执行", fact("health", hub.active_runs ?? "未报告")],
          ["等待", fact("health", hub.waiting_runs ?? "未报告")],
          ["排队", fact("health", hub.queued_runs ?? "未报告")],
          ["本页读取时间", lastReadAt || "读取中…"],
        ],
      ],
    ];
  };
  for (const source of active) source.pending = true;
  app.innerHTML = `<div class="pageShell v3OverviewPage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
      <div class="status bad hidden" role="alert"></div>
      <div class="v3StatusCards" aria-busy="true">${overviewCards().map(([title, rows]) => `<section class="settings-group v3StatusCard"><header class="settings-group-head"><h3>${escapeHtml(title)}</h3></header><div class="settings-group-body">${rows.map(([label, data]) => `<div class="v3Fact"><span>${escapeHtml(label)}</span><strong>${escapeHtml(data)}</strong></div>`).join("")}</div></section>`).join("")}
      <section class="settings-group v3GuidanceCard"><header class="settings-group-head"><h3>北辰中枢使用指导</h3></header><div class="settings-group-body v3GuidanceGrid">${[
        ["基本信息", "查看运行状态与错误记录", "basic-errors"],
        [v3Sections.forge.label, "修改人格、运行参数与模型服务", "persona-main"],
        [v3Sections.sequence.label, "查看工具能力与正式协议画布", "sequence-home"],
        [v3Sections.xingshi.label, "查看北辰中枢（AI）的记忆、笔记、人物关系和整理进度", "xingshi-overview"],
        ["外部渠道", "配置 QQ 和易辰原生框架对话", "external-framework"],
        [v3Sections.automation.label, "查看已登记的系统任务和自定义计划", "automation-system"],
      ]
        .map(
          ([title, text, view]) =>
            `<a href="${v3Href(view)}"><strong>${escapeHtml(title)}</strong><span>${escapeHtml(text)}</span></a>`,
        )
        .join("")}</div></section></div></div>`;
  const grid = app.querySelector(".v3StatusCards"),
    fields = grid.querySelectorAll(".v3StatusCard .v3Fact strong"),
    alert = app.querySelector(".v3OverviewPage > [role=alert]");
  const publish = () => {
    if (!viewScope.isCurrent() || !grid.isConnected) return;
    let index = 0;
    for (const [, rows] of overviewCards()) for (const [, value] of rows) {
      const field = fields[index++];
      if (field.textContent !== String(value)) field.textContent = String(value);
    }
    const failed = active.filter((source) => source.failed).map((source) => source.label);
    if (includeDesktopMode && sources.health.value && statusWorkModeLabel(sources.health.value.desktop_work_mode) === null)
      failed.push("工作状态");
    const message = failed.length ? `未能读取部分状态：${failed.join("、")}。暂未收到状态不代表已关闭，可稍后刷新。` : "";
    if (alert.textContent !== message) alert.textContent = message;
    alert.classList.toggle("hidden", !message);
    grid.setAttribute("aria-busy", String(running !== null || active.some((source) => source.pending)));
  };
  const read = () => {
    if (running) return running;
    for (const source of active) source.pending = true;
    publish();
    // Status owners settle independently; a slow optional read must not hold the first screen.
    running = Promise.all(active.map(async (source) => {
      try {
        const value = await source.read();
        if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Invalid status projection");
        source.value = value;
        source.failed = false;
      } catch (_) {
        source.value = null;
        source.failed = true;
      } finally {
        source.pending = false;
        publish();
      }
    })).finally(() => {
      lastReadAt = new Date().toLocaleString();
      running = null;
      publish();
    });
    return running;
  };
  createRefreshController({ refresh: read }).bind(app);
  mountV3PageFrame();
  await read();
}

function statusModelRoleState(role) {
  return role?.enabled === true ? "开启" : "未配置 / 关闭";
}

function statusWorkModeLabel(projection) {
  const modeId = projection?.mode_id;
  if (!Number.isSafeInteger(modeId) || modeId < 1 || typeof projection.title !== "string") return null;
  return projection.title ? `${modeId} · ${projection.title}` : String(modeId);
}

function statusComponentHealth(components, componentName) {
  const status = components?.[componentName]?.status;
  return typeof status === "string" && status ? status : "暂未收到状态";
}

function statusSequenceHealth(components) {
  const entries = [
    ["运行", "sequence_protocol_runtime"],
    ["目录", "sequence_protocol_registry"],
    ["接口", "sequence_protocol_interface_registry"],
  ]
    .map(([label, name]) => {
      const status = components?.[name]?.status;
      return typeof status === "string" && status ? `${label} ${status}` : null;
    })
    .filter(Boolean);
  return entries.length ? entries.join(" · ") : "暂未收到状态";
}

function statusEventSearchText(item) {
  return [
    item.timestamp,
    item.severity,
    item.record_kind,
    item.name,
    item.category,
    item.source_component,
    item.run_id,
    item.event_id,
    item.invocation_id,
  ]
    .filter((value) => value !== null && value !== undefined)
    .join(" ")
    .toLowerCase();
}

function statusEventDetail(item) {
  return Object.fromEntries(
    [
      "timestamp",
      "recorded_at",
      "severity",
      "record_kind",
      "category",
      "name",
      "source_component",
      "run_id",
      "invocation_id",
      "event_id",
      "snapshot_id",
      "tool_call_id",
      "generation",
      "payload_keys",
      "payload_sha256",
      "payload_size_bytes",
      "detail_ref",
      "event_ref",
    ]
      .filter((key) => item?.[key] !== null && item?.[key] !== undefined)
      .map((key) => [key, item[key]]),
  );
}

async function loadErrorLog() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true };
  const state = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  let query = "";
  const read = async () => {
    const offset = (state.page - 1) * state.pageSize;
    const value = await api(
      "/api/system_events?limit=" + state.pageSize + "&offset=" + offset,
    );
    if (!viewScope.isCurrent()) return;
    const source = value.records || [];
    const records = query
      ? source.filter((item) =>
          statusEventSearchText(item).includes(query.toLowerCase()),
        )
      : source;
    app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
      <section class="settings-group"><header class="settings-group-head"><div><h3>全部级别</h3></div><label class="settings-field"><span>筛选当前页</span><input id="errorFilter" type="search" value="${escapeHtml(query)}" placeholder="级别、类别、来源、运行标识或事件名"></label></header>
      <div class="settings-group-body"><div class="settings-table-scroll"><table class="v3Table"><thead><tr><th>时间</th><th>级别</th><th>类别</th><th>事件</th><th>来源</th><th>关联</th><th></th></tr></thead><tbody>${records.map((item, index) => `<tr><td>${escapeHtml(item.timestamp || "-")}</td><td>${escapeHtml(item.severity || "未报告")}</td><td>${escapeHtml(item.record_kind || "未报告")}</td><td>${escapeHtml(item.name || "-")}</td><td>${escapeHtml(item.source_component || "-")}</td><td>${escapeHtml(item.run_id || item.event_id || item.invocation_id || "-")}</td><td><button class="secondary" data-error-detail="${index}">查看</button></td></tr>`).join("") || '<tr><td colspan="7">当前页没有系统事件。</td></tr>'}</tbody></table></div><div id="errorPager"></div><pre id="errorDetail" class="hidden"></pre></div></section></div>`;
    byId("errorFilter").onchange = (event) => {
      query = event.target.value.trim();
      read();
    };
    app.querySelectorAll("[data-error-detail]").forEach(
      (button) =>
        (button.onclick = () => {
          const detail = byId("errorDetail");
          detail.textContent = JSON.stringify(
            statusEventDetail(records[Number(button.dataset.errorDetail)]),
            null,
            2,
          );
          detail.classList.remove("hidden");
        }),
    );
    renderPager(
      byId("errorPager"),
      state,
      value.total || 0,
      (next) => {
        Object.assign(state, next);
        return read();
      },
      { label: "系统日志" },
    );
    createRefreshController({ refresh: read }).bind(app);
    mountV3PageFrame();
  };
  await read();
}
async function loadSettings(initialSection = "activity") {
  app.innerHTML = `<div class="hubSettingsShell"><aside class="hubSettingsNav" aria-label="模块一页面">
    <header><strong>模块一</strong><span>运行与任务生命周期</span></header>
    <button data-section="activity">任务与运行状态</button>
    <button data-section="runtime">运行设置</button>
    <button data-section="persona">人格与工作状态</button>
    </aside><section id="hubSettingsBody" class="hubSettingsBody"></section></div>`;
  const body = byId("hubSettingsBody");
  let requestGeneration = 0;
  const open = async (section) => {
    const generation = ++requestGeneration;
    const isCurrent = () =>
      generation === requestGeneration && body.isConnected;
    document
      .querySelectorAll(".hubSettingsNav button")
      .forEach((button) =>
        button.setAttribute(
          "aria-current",
          button.dataset.section === section ? "page" : "false",
        ),
      );
    body.innerHTML = '<div class="status">正在读取设置...</div>';
    try {
      if (section === "persona") await loadHub(body, isCurrent);
      else if (section === "runtime")
        await loadModule01RuntimeSettings(body, isCurrent);
      else if (section === "terminal") await loadTerminal(body, isCurrent);
      else if (section === "records") await loadTrace(body, isCurrent);
      else await loadModule01Activity(body, isCurrent);
    } catch (error) {
      if (isCurrent())
        body.innerHTML =
          '<div class="message error">' + escapeHtml(error.message) + "</div>";
    }
  };
  document
    .querySelectorAll(".hubSettingsNav button")
    .forEach((button) => (button.onclick = () => open(button.dataset.section)));
  await open(initialSection);
}
