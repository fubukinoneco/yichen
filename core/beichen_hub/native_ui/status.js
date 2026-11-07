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
  host.innerHTML = `<div class="settingsPageHeader"><div><h2>内部活动</h2>
    <p>只读查看耐久运行投影；排队不等于北辰已经接收，模型输出也不等于可靠发送。</p></div>
    <button id="refreshModule01Activity" class="secondary">刷新</button></div>
    <div class="runtimeMetricGrid"><div class="runtimeMetric"><span>运行状态</span><strong>${escapeHtml(
      runtime.status || runtime.lifecycle_status || "未报告",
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
  const read = async () => {
    const results = await Promise.allSettled([
      api("/api/module01/activity"),
      api("/api/health"),
      api("/api/settings"),
      api("/api/onebot/settings"),
      embedded
        ? beichenSettingsHostRequest("work_mode_read", {}).catch(() => null)
        : Promise.resolve(null),
    ]);
    if (!viewScope.isCurrent()) return;
    const value = (index) =>
      results[index].status === "fulfilled" ? results[index].value : null;
    const activity = value(0) || {},
      health = value(1) || {},
      roles = value(2) || {},
      onebot = value(3) || {},
      workMode = value(4);
    const runtime = activity.runtime || {},
      hub = health.hub || {},
      frontend = health.frontend || {},
      componentHealth = hub.component_health || {};
    const cards = [
      [
        "常规状态",
        [
          ["名称", assistantName],
          ["当前工作状态", statusWorkModeLabel(workMode)],
          [
            "运行状态",
            String(
              runtime.status ||
                runtime.lifecycle_status ||
                hub.status ||
                "未报告",
            ),
          ],
          ["运行 generation", String(runtime.generation ?? "-")],
        ],
      ],
      [
        "模型信息",
        [
          ["默认模型", statusSelectedModelLabel(roles)],
          ["视觉", statusModelRoleState(roles.roles?.vision)],
          ["语音识别", statusModelRoleState(roles.roles?.stt)],
          ["语音合成", statusModelRoleState(roles.roles?.tts)],
        ],
      ],
      [
        "连接状态",
        [
          ["易辰框架", "未报告"],
          ["北辰中枢", hub.status || "未报告"],
          ["管理界面", frontend.status || "未报告"],
          ["QQ / OneBot", onebot.onebot_server?.status || "未报告"],
          [
            "QQ 已连接客户端",
            String(onebot.onebot_server?.connected_clients ?? "未报告"),
          ],
          ["最近连接错误", value(3) ? onebot.onebot_server?.last_error || "无" : "未报告"],
        ],
      ],
      [
        "核心健康",
        [
          ["运行核心", hub.status || "未报告"],
          ["星核熔炉", roles.selected ? "已选择模型" : "未选择模型"],
          ["序轨协议", statusSequenceHealth(componentHealth)],
          ["星识云图", statusComponentHealth(componentHealth, "xingshi_graph")],
          [
            "自动任务",
            statusComponentHealth(componentHealth, "schedule_event_source"),
          ],
        ],
      ],
      [
        "运行摘要",
        [
          ["当前执行", String(runtime.active_runs ?? 0)],
          ["等待", String(runtime.waiting_runs ?? 0)],
          ["排队", String(runtime.queued_runs ?? 0)],
          ["本页读取时间", new Date().toLocaleString()],
        ],
      ],
    ];
    const unavailable = results.slice(0, 4).flatMap((result, index) => result.status === "rejected" ? [["内部活动", "核心健康", "模型设置", "QQ 连接"][index]] : []);
    app.innerHTML = `<div class="pageShell v3OverviewPage"><header class="pageIntro"><div><h2>状态概览</h2></div>${refreshToolbarMarkup()}</header>
      ${unavailable.length ? `<div class="status bad" role="alert">部分状态读取失败：${escapeHtml(unavailable.join("、"))}。未报告不代表已关闭，可稍后刷新。</div>` : ""}
      <div class="v3StatusCards">${cards.map(([title, rows]) => `<section class="surface v3StatusCard"><header class="sectionHeader"><h3>${escapeHtml(title)}</h3></header><div class="sectionBody">${rows.map(([label, data]) => `<div class="v3Fact"><span>${escapeHtml(label)}</span><strong>${escapeHtml(data)}</strong></div>`).join("")}</div></section>`).join("")}
      <section class="surface v3GuidanceCard"><header class="sectionHeader"><h3>北辰中枢使用指导</h3></header><div class="sectionBody v3GuidanceGrid">${[
        ["基本信息面板", "查看运行状态与错误记录", "basic-errors"],
        ["星核熔炉", "修改人格、运行参数与模型渠道", "persona-main"],
        ["序轨协议", "查看工具能力与正式协议画布", "sequence-home"],
        ["星识云图", "查看并维护认知与关系数据", "xingshi-overview"],
        ["外部渠道", "配置 QQ 并查看易辰连接", "external-framework"],
        ["自动任务模块", "查看系统任务与自由计划", "automation-system"],
      ]
        .map(
          ([title, text, view]) =>
            `<a href="${v3Href(view)}"><strong>${escapeHtml(title)}</strong><span>${escapeHtml(text)}</span></a>`,
        )
        .join("")}</div></section></div></div>`;
    const controller = createRefreshController({
      refresh: read,
    });
    controller.bind(app);
    mountV3PageFrame();
  };
  await read();
}

function statusModelRoleState(role) {
  return role?.enabled === true ? "开启" : "未配置 / 关闭";
}

function statusWorkModeLabel(projection) {
  const modeId = Number(projection?.target_work_mode_id);
  if (!Number.isSafeInteger(modeId) || modeId < 1) return "未报告";
  const mode = (projection.persona?.work_modes || []).find(
    (item) => Number(item.mode_id) === modeId,
  );
  return mode?.title ? `${modeId} · ${mode.title}` : String(modeId);
}

function statusComponentHealth(components, componentName) {
  const status = components?.[componentName]?.status;
  return typeof status === "string" && status ? status : "未报告";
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
  return entries.length ? entries.join(" · ") : "未报告";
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
    app.innerHTML = `<div class="pageShell"><header class="pageIntro"><div><h2>运行日志</h2></div>${refreshToolbarMarkup()}</header>
      <section class="surface"><header class="sectionHeader"><div><h3>全部级别</h3></div><label class="field"><span>筛选当前页</span><input id="errorFilter" type="search" value="${escapeHtml(query)}" placeholder="级别、类别、来源、运行标识或事件名"></label></header>
      <div class="sectionBody"><div class="tableScroll"><table class="v3Table"><thead><tr><th>时间</th><th>级别</th><th>类别</th><th>事件</th><th>来源</th><th>关联</th><th></th></tr></thead><tbody>${records.map((item, index) => `<tr><td>${escapeHtml(item.timestamp || "-")}</td><td>${escapeHtml(item.severity || "未报告")}</td><td>${escapeHtml(item.record_kind || "未报告")}</td><td>${escapeHtml(item.name || "-")}</td><td>${escapeHtml(item.source_component || "-")}</td><td>${escapeHtml(item.run_id || item.event_id || item.invocation_id || "-")}</td><td><button class="secondary" data-error-detail="${index}">查看</button></td></tr>`).join("") || '<tr><td colspan="7">当前页没有系统事件。</td></tr>'}</tbody></table></div><div id="errorPager"></div><pre id="errorDetail" class="hidden"></pre></div></section></div>`;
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
    <button data-section="activity">内部活动</button>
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
