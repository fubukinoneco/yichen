async function loadAutomation() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  const board = v3View === "automation-free" ? "free" : "system";
  const system = board === "system";
  const page = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  let value = null,
    selectedId = null,
    dirty = false,
    formalSettings = null, writing = false;
  viewScope.onBeforeLeave(() => writing ? { kind: "block", message: "正在提交并核对任务设置，请等待结果。" }
    : dirty ? { kind: "confirm", message: "离开将放弃未保存的任务设置，是否继续？" } : null);
  const read = async ({ force = false, renderPage = true } = {}) => {
    if (dirty && !force) throw new Error("当前有未保存修改，请先保存或放弃");
    const responses = await Promise.all([
      api(
        `/api/automation?board=${board}&page=${page.page}&page_size=${page.pageSize}`,
      ),
      system && embedded
        ? xingshiFormalHostRequest("settings_get", {}).catch(() => null)
        : Promise.resolve(null),
    ]);
    if (!viewScope.isCurrent()) return;
    if (dirty && !force) throw new Error("读取期间已有未保存修改，结果未覆盖当前输入");
    const next = responses[0];
    if (
      !next ||
      !Array.isArray(next.items) ||
      !Number.isSafeInteger(next.total)
    )
      throw new Error("自动任务分页读取合同无效");
    if (!renderPage) return { value: next, formalSettings: responses[1] };
    value = next;
    formalSettings = responses[1];
    page.page = value.page;
    page.pageSize = value.page_size;
    render();
  };
  const render = () => {
    if (!viewScope.isCurrent()) return;
    dirty = false;
    app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
      ${system ? renderXingshiAutomationControl(formalSettings) : ""}
      <section class="settings-group"><header class="settings-group-head"><h3>${system ? "已登记的系统任务" : "自定义计划"}</h3></header><div class="settings-group-body"><div class="settings-table-scroll"><table class="v3Table"><thead>${system ? "<tr><th>任务</th><th>领域</th><th>时间</th><th>模式</th><th>状态</th><th></th></tr>" : "<tr><th>计划</th><th>规划者</th><th>计划状态</th><th>最近执行</th><th>下次触发</th><th></th></tr>"}</thead><tbody>${value.items.map((item) => (system ? systemTaskRow(item) : freePlanRow(item))).join("") || `<tr><td colspan="6">当前没有${system ? "已登记的系统任务" : "自定义计划"}。</td></tr>`}</tbody></table></div><div id="automationPager"></div><div id="automationDetail"></div><div id="automationState" class="status"></div></div></section></div>`;
    renderPager(
      byId("automationPager"),
      page,
      value.total,
      (next) => {
        Object.assign(page, next);
        return read();
      },
      { label: system ? "已登记的系统任务" : "自定义计划" },
    );
    app.querySelectorAll("[data-automation-detail]").forEach(
      (button) =>
        (button.onclick = () => {
          if (writing || dirty && !confirm("切换任务将放弃未保存的设置，是否继续？")) return;
          dirty = false;
          selectedId = button.dataset.automationDetail;
          renderAutomationDetail();
        }),
    );
    if (system) bindXingshiControl();
    createRefreshController({ refresh: read, hasDraft: () => dirty }).bind(app);
    mountV3PageFrame();
  };
  const renderAutomationDetail = () => {
    if (!viewScope.isCurrent()) return;
    const item = value.items.find(
        (candidate) =>
          (candidate.task_id || candidate.schedule_id) === selectedId,
      ),
      host = byId("automationDetail");
    if (!item) {
      host.innerHTML = "";
      return;
    }
    if (board === "free") {
      host.innerHTML = `<section class="settings-group"><header class="settings-group-head"><div><h3>${escapeHtml(item.name_zh || item.title || item.schedule_id)}</h3><p>${escapeHtml(item.schedule_id)}</p></div><button id="closeAutomationDetail" class="secondary">关闭</button></header><div class="v3DefinitionGrid">${[
        ["目标", item.goal],
        ["内容", item.content],
        ["时间规则", item.execution_time || item.trigger],
        ["执行身份", item.registered_permissions?.includes("workspace.write") ? "本机登记身份（工作区写入）" : "北辰中枢"],
        ["补做", item.make_up_label || (item.make_up ? "是" : "否")],
        ["通知", freePlanNotification(item, true)],
        ["最近执行", freePlanResult(item)],
        ...(item.last_result ? [["执行记录", item.last_result]] : []),
      ]
        .map(
          ([label, data]) =>
            `<div><span>${escapeHtml(label)}</span><pre>${escapeHtml(typeof data === "string" ? data : JSON.stringify(data ?? null, null, 2))}</pre></div>`,
        )
        .join(
          "",
        )}</div><div class="settings-actions"><button id="disableFreePlan" class="secondary">停用</button><button id="deleteFreePlan" class="danger">删除</button></div></section>`;
      byId("closeAutomationDetail").onclick = () => {
        selectedId = null;
        renderAutomationDetail();
      };
      byId("disableFreePlan").onclick = () => mutateFree("disable");
      byId("deleteFreePlan").onclick = () => mutateFree("delete");
      return;
    }
    const settings = item.editable_settings || {};
    host.innerHTML = `<section class="settings-group"><header class="settings-group-head"><div><h3>${escapeHtml(item.display_name || item.name_zh || item.task_id)}</h3><p>${escapeHtml(item.task_id)}</p></div><button id="closeAutomationDetail" class="secondary">关闭</button></header>${
      Object.keys(settings).length
        ? `<div class="settings-field-grid">${Object.entries(settings)
            .map(([key, val]) =>
              typeof val === "boolean"
                ? `<label class="toggleOption"><input data-setting="${escapeHtml(key)}" type="checkbox" ${val ? "checked" : ""}>${escapeHtml(key)}</label>`
                : `<label class="settings-field"><span>${escapeHtml(key)}</span><input data-setting="${escapeHtml(key)}" value="${escapeHtml(val)}"></label>`,
            )
            .join(
              "",
            )}</div><div class="settings-actions"><button id="saveAutomationSettings">保存可修改项</button></div>`
        : '<div class="v3ReadonlyBlock"><strong>此任务没有可修改的设置</strong><span>这里仅显示任务状态和执行结果。</span></div>'
    }<div class="v3DefinitionGrid"><div><span>执行规则（原始数据）</span><pre>${escapeHtml(JSON.stringify(item.trigger || item.execution_time || null, null, 2))}</pre></div><div><span>运行状态（原始数据）</span><pre>${escapeHtml(JSON.stringify(item.health || null, null, 2))}</pre></div></div></section>`;
    byId("closeAutomationDetail").onclick = () => {
      if (writing || dirty && !confirm("关闭将放弃未保存的任务设置，是否继续？")) return;
      dirty = false;
      selectedId = null;
      renderAutomationDetail();
    };
    host.querySelectorAll("[data-setting]").forEach(
      (input) =>
        (input.oninput = () => {
          dirty = true;
        }),
    );
    if (byId("saveAutomationSettings"))
      byId("saveAutomationSettings").onclick = () => saveSystemSettings(item);
  };
  const saveSystemSettings = async (item) => {
    if (writing || !viewScope.isCurrent()) return;
    const host = byId("automationDetail"),
      state = byId("automationState"),
      settings = {};
    host.querySelectorAll("[data-setting]").forEach((input) => {
      settings[input.dataset.setting] =
        input.type === "checkbox"
          ? input.checked
          : Number.isFinite(Number(input.value)) && input.value.trim() !== ""
            ? Number(input.value)
            : input.value;
    });
    let submitted = false;
    const button = byId("saveAutomationSettings");
    const controls = [...host.querySelectorAll("input,button")].map(control => [control, control.disabled]);
    writing = true;
    controls.forEach(([control]) => { control.disabled = true; });
    try {
      state.className = "status";
      state.textContent = "正在保存并回读...";
      if (item.task_type === "xingshi_formal_task") {
        const before = await xingshiFormalHostRequest("settings_get", {});
        await xingshiFormalHostRequest("settings_update", {
          enabled: Boolean(before.enabled),
          timezone_name: String(settings.timezone_name || before.timezone_name),
          expected_revision: before.revision,
        });
        submitted = true;
        const after = await xingshiFormalHostRequest("settings_get", {});
        if (
          String(after.timezone_name) !==
            String(settings.timezone_name || before.timezone_name) ||
          Number(after.revision) <= Number(before.revision)
        )
          throw new Error("保存校验失败：星识任务设置未生效");
      } else {
        await api(
          "/api/automation/tasks",
          jsonBody({ task_id: item.task_id, settings }),
        );
        submitted = true;
      }
      const snapshot = await read({ force: true, renderPage: false });
      if (!viewScope.isCurrent()) return;
      const confirmed = snapshot.value.items.find(
        (candidate) => candidate.task_id === item.task_id,
      );
      if (!confirmed) throw new Error("保存校验失败：当前页未回读到任务");
      if (
        Object.entries(settings).some(
          ([key, val]) =>
            JSON.stringify(confirmed.editable_settings?.[key]) !==
            JSON.stringify(val),
        )
      )
        throw new Error("保存校验失败：任务设置未按提交内容回读");
      value = snapshot.value; formalSettings = snapshot.formalSettings;
      dirty = false;
      render();
      renderAutomationDetail();
      byId("automationState").textContent = "已保存并回读确认";
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      const current = byId("automationState") || state;
      current.textContent =
        (submitted ? "设置已提交，但未能确认最新状态：" : "保存失败：") +
        (error.message || String(error));
      current.className = "status bad";
    } finally {
      writing = false;
      controls.forEach(([control, disabled]) => { if (control.isConnected) control.disabled = disabled; });
      if (button?.isConnected) button.disabled = false;
    }
  };
  const mutateFree = async (action) => {
    if (writing || !viewScope.isCurrent()) return;
    const state = byId("automationState");
    if (
      !confirm(
        action === "delete"
          ? "确认删除计划？既有执行事实不会被抹除。"
          : "确认停用计划？",
      )
    )
      return;
    let submitted = false;
    writing = true;
    try {
      const targetId = selectedId;
      await api(
        `/api/automation/free_plan/${action}`,
        jsonBody({ schedule_id: targetId }),
      );
      submitted = true;
      selectedId = null;
      await read();
      if (!viewScope.isCurrent()) return;
      const still = value.items.find((item) => item.schedule_id === targetId);
      if (action === "delete" && still)
        throw new Error("删除校验失败：计划仍在当前页");
      if (action === "disable" && still && still.status !== "disabled")
        throw new Error("停用校验失败：计划状态未更新");
      byId("automationState").textContent =
        action === "delete" ? "计划已删除并回读" : "计划已停用并回读";
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      const current = byId("automationState") || state;
      current.textContent =
        (submitted ? "操作已提交，但未能确认最新状态：" : "操作失败：") +
        (error.message || String(error));
      current.className = "status bad";
    } finally {
      writing = false;
    }
  };
  const bindXingshiControl = () => {
    const input = byId("xingshiAutomationEnabled");
    if (!input) return;
    input.onchange = async () => {
      if (writing || !viewScope.isCurrent()) return;
      const state = byId("xingshiAutomationState");
      try {
        input.disabled = true;
        writing = true;
        const before = await xingshiFormalHostRequest("settings_get", {});
        await xingshiFormalHostRequest("settings_update", {
          enabled: input.checked,
          timezone_name: before.timezone_name,
          expected_revision: before.revision,
        });
        const after = await xingshiFormalHostRequest("settings_get", {});
        if (!viewScope.isCurrent()) return;
        if (
          after.enabled !== input.checked ||
          Number(after.revision) <= Number(before.revision)
        )
          throw new Error("保存校验失败：自动整理开关未生效");
        state.textContent = "已保存并回读确认";
      } catch (error) {
        if (!viewScope.isCurrent()) return;
      state.textContent = "还不能确认是否已保存。请先刷新状态核对：" + (error.message || String(error));
      state.className = "status bad";
      } finally {
        writing = false;
        if (viewScope.isCurrent()) input.disabled = false;
      }
    };
  };
  await read();
}

const automationTime = (item) =>
  item.next_fire_at ||
  item.execution_time?.run_at ||
  item.trigger?.local_time ||
  item.trigger?.trigger_type ||
  "未声明";
const automationHealth = (item) =>
  item.health?.status || item.health?.phase || item.status || "暂未收到状态";
const freePlanNotification = (item, includePrompt = false) => {
  if (item.notify_beichen !== true) return "关闭";
  const prompt = String(item.notification_prompt || "").trim();
  return includePrompt && prompt ? `通知北辰中枢（AI）\n${prompt}` : "通知北辰中枢（AI）";
};
const systemTaskRow = (item) =>
  `<tr><td><strong>${escapeHtml(item.name_zh || item.display_name || item.task_id)}</strong><div class="mini">${escapeHtml(item.task_id)}</div></td><td>${escapeHtml(item.module_name || item.module_id || "-")}</td><td>${escapeHtml(automationTime(item))}</td><td>${escapeHtml(item.execution_mode_label || item.execution_mode || "-")}</td><td>${escapeHtml(automationHealth(item))}</td><td><button class="secondary" data-automation-detail="${escapeHtml(item.task_id)}">查看详情</button></td></tr>`;
const freePlanResult = (item) => {
  const result = item.last_result;
  if (!result) return "暂无记录";
  if (result.receipt?.status === "effect_unknown") return "还不能确认执行结果";
  if (result.receipt?.status === "blocked") return "执行被阻止";
  if (result.status === "completed") {
    if (result.receipt?.receipt_type === "free_plan_script_operation") return "脚本已执行";
    return result.run_id ? "北辰中枢（AI）已完成本轮任务" : "本次已完成";
  }
  return ({
    claimed: "已领取", submitted: "已提交", coalesced: "已合并",
    skipped: "已跳过", failed: "执行失败",
  })[result.status] || "暂未收到执行状态";
};
const freePlanRow = (item) => {
  const state = { active: "启用中", completed: "已结束", cancelled: "已停用", deleted: "已删除" };
  const next = item.status === "active" ? item.next_fire_at : null;
  return `<tr>
    <td><strong>${escapeHtml(item.name_zh || item.title || item.schedule_id)}</strong><div class="mini">${escapeHtml(item.schedule_id)} · ${escapeHtml(freePlanNotification(item))}</div></td>
    <td>${escapeHtml(item.planner_display || item.planner?.display_name || item.planner || "北辰中枢")}</td>
    <td>${escapeHtml(state[item.status] || "暂未收到状态")}</td>
    <td>${escapeHtml(freePlanResult(item))}</td>
    <td>${escapeHtml(next || "-")}</td>
    <td><button class="secondary" data-automation-detail="${escapeHtml(item.schedule_id)}">查看详情</button></td>
  </tr>`;
};

function renderXingshiAutomationControl(settings) {
  return `<section class="settings-group"><header class="settings-group-head"><div><h3>自动整理记忆与认知</h3><p>关闭后不再启动新的定期整理。后台已接手的任务会继续，已获准的手动整理不受影响。</p></div><label class="toggleOption"><input id="xingshiAutomationEnabled" type="checkbox" ${settings?.enabled ? "checked" : ""} ${settings ? "" : "disabled"}>启用自动整理</label></header><div class="settings-group-body"><div id="xingshiAutomationState" class="status">${settings ? "" : "当前无法读取开关状态。请在已登录的易辰桌面刷新。"}</div></div></section>`;
}
