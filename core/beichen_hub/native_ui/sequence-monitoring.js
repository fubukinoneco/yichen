const sequenceAlertLabels = {
  execution_failed: "执行失败", repeated_errors: "反复出错", request_budget: "请求超阈值",
  token_budget: "Token 超阈值", elapsed_time: "耗时超阈值", version_change: "版本变化",
  coverage_gap: "监控存在缺口", partial_observation: "部分证据",
};
const sequenceOutcomeLabels = { succeeded: "完成", failed: "失败", denied: "拒绝", cancelled: "取消", unknown: "还不能确认结果" };
const sequenceMetricLabels = { observed_requests: "请求数", actual_total_tokens: "Token", elapsed_ms: "耗时（ms）" };

async function mountSequenceOverviewAlerts(root, isCurrent) {
  if (!root || !isCurrent()) return;
  root.classList.add("settings-group", "sequenceMonitor");
  root.innerHTML = `<header class="settings-group-head"><h3>运行提醒</h3>
    <a class="secondary" href="${escapeHtml(v3Href("sequence-development"))}">使用记录与提醒</a></header>
    <div class="settings-group-body" data-monitor-alerts role="status">正在读取…</div>`;
  const alerts = root.querySelector("[data-monitor-alerts]");
  try {
    const value = await beichenSettingsHostRequest("sequence_monitoring",
      { action: "snapshot", harness: "beichen", view: "overview", offset: 0, expected: null });
    if (!isCurrent() || !root.isConnected) return;
    const categories = Object.entries(value.categories || {});
    alerts.innerHTML = (categories.length
      ? `<div class="settings-actions">${categories.map(([kind, count]) =>
          `<span>${escapeHtml(sequenceAlertLabels[kind] || kind)} <strong>${escapeHtml(count)}</strong></span>`).join("")}</div>`
      : `<p>${value.alert_scope_partial ? "已读范围内无提醒" : "暂无提醒"}</p>`)
      + (value.alert_scope_partial ? '<p class="muted">这里只显示你有权查看的部分资源。</p>' : "")
      + ((value.recent_alerts || []).length ? `<ul>${value.recent_alerts.map((item) => `<li>
          <strong>${escapeHtml(item.title)}</strong>
          ${escapeHtml([...new Set([...item.alerts.map((entry) => sequenceAlertLabels[entry.type]),
            ...item.version_changes.map(() => sequenceAlertLabels.version_change)])].filter(Boolean).join("、"))}</li>`).join("")}</ul>` : "");
  } catch {
    if (isCurrent() && root.isConnected) alerts.textContent = "监控暂不可用";
  }
}

function renderSequenceDevelopment(resources, isCurrent) {
  app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    <div id="sequenceDevelopment"></div></div>`;
  createRefreshController({ refresh: () => loadSequence() }).bind(app);
  mountV3PageFrame();
  return mountSequenceMonitoring(byId("sequenceDevelopment"), resources, isCurrent);
}

function mountSequenceEditAuthorizations(panel, isCurrent) {
  const body = panel.querySelector("[data-edit-body]");
  const status = panel.querySelector("[data-edit-status]");
  const button = panel.querySelector("[data-edit-refresh]");
  const call = payload => beichenSettingsHostRequest("sequence_edit", payload);
  const active = () => isCurrent() && panel.isConnected && panel.open;
  const kinds = { tool: "工具", mcp: "MCP", skill: "技能（Skill）", ability: "能力流程" };
  let attempt = 0;
  let changing = false;

  const load = async (message = "") => {
    const revision = ++attempt;
    status.textContent = "正在读取…";
    body.replaceChildren();
    try {
      const result = await call({ action: "list" });
      if (!active() || revision !== attempt) return;
      const rows = result.proposals;
      status.textContent = message || (rows.length ? "" : "暂无待处理修改");
      body.innerHTML = rows.map((item, index) => `<details data-edit-proposal="${index}">
        <summary>${escapeHtml(item.display_name)} · ${escapeHtml(kinds[item.target.kind])}
          · ${item.state === "publishing" ? "正在发布" : item.state === "granted" ? "已授权" : "待授权"}</summary>
        <div class="settings-group-body" data-edit-preview></div></details>`).join("");
      body.querySelectorAll("[data-edit-proposal]").forEach(row => {
        let previewAttempt = 0;
        row.addEventListener("toggle", async () => {
          const previewCall = ++previewAttempt;
          if (!row.open || !active()) return;
          const item = rows[Number(row.dataset.editProposal)];
          const reference = { proposal_id: item.proposal_id, candidate_sha256: item.candidate_sha256 };
          const detail = row.querySelector("[data-edit-preview]");
          detail.textContent = "正在读取候选修订…";
          const visible = () => active() && revision === attempt && row.open && previewCall === previewAttempt;
          try {
            const selected = await call({ action: "preview", ...reference });
            if (!visible() || selected.candidate_sha256 !== reference.candidate_sha256 ||
                selected.proposal_id !== reference.proposal_id) return;
            const preview = selected.preview;
            detail.innerHTML = `<p>${escapeHtml(selected.reason)}</p>
              <dl><dt>资源</dt><dd><code>${escapeHtml(selected.target.package_id)}</code></dd>
              <dt>项目与会话</dt><dd><code>${escapeHtml(selected.project_id)}</code> / <code>${escapeHtml(selected.conversation_id)}</code></dd>
              <dt>原版本</dt><dd><code>${escapeHtml(selected.base.version)}</code> · 修订 ${escapeHtml(selected.base.revision)}</dd>
              <dt>原版本摘要</dt><dd><code>${escapeHtml(selected.base.manifest_sha256)}</code></dd>
              <dt>候选版本</dt><dd><code>${escapeHtml(selected.new_version)}</code></dd>
              <dt>候选摘要</dt><dd><code>${escapeHtml(selected.candidate_sha256)}</code></dd>
              <dt>原定义</dt><dd>${escapeHtml(preview.previous_display_name)}：${escapeHtml(preview.previous_description)}</dd>
              <dt>候选定义</dt><dd>${escapeHtml(preview.display_name)}：${escapeHtml(preview.description)}</dd></dl>
              ${selected.material_text === null ? "" : `<details><summary>候选材料与摘要</summary>
                <p>原摘要 <code>${escapeHtml(preview.previous_material_sha256)}</code></p>
                <p>新摘要 <code>${escapeHtml(preview.material_sha256)}</code></p>
                <pre class="prewrap">${escapeHtml(selected.material_text)}</pre></details>`}
              ${(selected.skill_materials || []).map((member, index) => {
                const pin = preview.members[index];
                return `<details><summary><code>${escapeHtml(member.path)}</code></summary>
                  <p>原摘要 <code>${escapeHtml(pin.previous_sha256 || "新文件")}</code></p>
                  <p>新摘要 <code>${escapeHtml(pin.sha256)}</code></p>
                  <pre class="prewrap">${escapeHtml(member.text)}</pre></details>`;
              }).join("")}
              <div class="settings-actions">
                ${selected.state !== "awaiting_authority" ? "" : '<button type="button" class="primary" data-edit-action="grant">授权一次发布</button>'}
                <button type="button" data-edit-action="revoke">撤销</button>
              </div>`;
            detail.querySelectorAll("[data-edit-action]").forEach(element => {
              element.onclick = async () => {
                if (changing || !visible()) return;
                changing = true;
                for (const control of detail.querySelectorAll("button")) control.disabled = true;
                try {
                  const action = element.dataset.editAction;
                  await call({ action, ...reference });
                  if (active()) await load(action === "grant" ? `已授权一次发布，最长 ${result.grant_seconds} 秒` : "已撤销");
                } catch {
                  if (active()) await load("更改未确认，已重新读取当前授权");
                } finally {
                  changing = false;
                }
              };
            });
          } catch {
            if (visible()) detail.textContent = "候选已变更或不可用";
          }
        });
      });
    } catch {
      if (active() && revision === attempt) status.textContent = "当前无法读取；仅本机核心管理员可管理授权";
    }
  };
  button.onclick = () => { if (!changing) void load(); };
  panel.addEventListener("toggle", () => {
    if (panel.open) void load();
    else { ++attempt; body.replaceChildren(); }
  });
}

async function mountSequenceMonitoring(root, resourceProjection, isCurrent) {
  if (!root || !resourceProjection?.views || !isCurrent()) return;
  const viewCurrent = isCurrent;
  isCurrent = () => viewCurrent() && root.isConnected;
  const call = (payload) => beichenSettingsHostRequest("sequence_monitoring", payload);
  const id = () => [...crypto.getRandomValues(new Uint8Array(16))]
    .map((value) => value.toString(16).padStart(2, "0")).join("");
  const label = sequenceAlertLabels, outcomes = sequenceOutcomeLabels;
  const categories = { tools: "工具组", mcp: "MCP", skills: "技能（Skill）" };
  const rules = {
    error_threshold: "单次调用独立错误数", request_threshold: "单次调用请求数",
    token_threshold: "单次调用 Token", duration_ms_threshold: "单次调用耗时（ms）",
    relative_request_threshold: "请求数相对变化", relative_token_threshold: "Token 相对变化",
    relative_duration_threshold: "耗时相对变化", minimum_samples: "每版本最少样本",
  };
  root.classList.add("settings-group", "sequenceMonitor");
  let harness = "beichen", view = "tools", offset = 0, expected = null, refresh = 0, editing = false, selectedPane = "records";
  root.innerHTML = `<header class="settings-group-head"><h3>使用记录与提醒</h3>
    <label class="settings-field"><span>执行环境</span><select data-monitor-harness>
      <option value="beichen">北辰中枢（AI）</option><option value="workbench">对话工作台</option>
    </select></label><label class="settings-field"><span>资源</span><select data-monitor-view>
      ${Object.entries(categories).map(([kind, name]) => `<option value="${kind}">${name}</option>`).join("")}
    </select></label></header><div class="settings-group-body">
      <div class="settings-actions" role="group" aria-label="使用记录视图">
        <button type="button" data-monitor-pane="records" aria-pressed="true">记录与版本</button>
        <button type="button" data-monitor-pane="links" aria-pressed="false">调用过程</button>
      </div><p class="muted" data-monitor-status role="status"></p><div data-monitor-body></div>
      <details data-sequence-edit-panel><summary>对话工作台修改授权</summary><div class="settings-group-body">
        <p class="muted" data-edit-status role="status"></p><div data-edit-body></div>
        <button type="button" data-edit-refresh>刷新授权</button>
      </div></details></div>`;
  mountSequenceEditAuthorizations(root.querySelector("[data-sequence-edit-panel]"), isCurrent);
  const status = root.querySelector("[data-monitor-status]"), body = root.querySelector("[data-monitor-body]");
  const harnessField = root.querySelector("[data-monitor-harness]");
  const viewField = root.querySelector("[data-monitor-view]");
  const counts = (values, labels = {}) => Object.entries(values || {})
    .map(([kind, count]) => `${labels[kind] || kind} ${count}`).join(" · ");
  const optional = (value) => value ?? "未观测";
  const token = (value) => value.known_sum == null ? "未报告" :
    `${value.known_sum}${value.unknown_count ? `（${value.unknown_count} 项未知）` : ""}`;
  const updatePane = () => {
    root.querySelectorAll("[data-monitor-pane]").forEach((button) =>
      button.setAttribute("aria-pressed", String(button.dataset.monitorPane === selectedPane)));
    body.querySelectorAll("[data-monitor-panel]").forEach((panel) =>
      { panel.hidden = panel.dataset.monitorPanel !== selectedPane; });
  };
  root.querySelectorAll("[data-monitor-pane]").forEach((button) => button.onclick = () => {
    selectedPane = button.dataset.monitorPane;
    updatePane();
  });
  const render = async () => {
    const attempt = ++refresh;
    status.textContent = "正在读取…";
    body.replaceChildren();
    try {
      const value = await call({ action: "snapshot", harness, view, offset, expected });
      if (!isCurrent() || attempt !== refresh) return;
      const resources = Array.isArray(value.resources) ? value.resources : [];
      const categories = Object.entries(value.categories || {});
      status.textContent = value.coverage_gap ? "监控存在证据缺口" :
        resources.some((item) => item.retained_invocations) ? "" : "本页未观测到调用";
      const table = resources.length ? `<div class="settings-table-scroll sequenceMonitorRecords"><table><thead><tr><th>资源</th><th>调用结果</th><th>已观测尝试</th><th>可归属请求</th><th>实际 Token</th><th>提醒</th></tr></thead><tbody>
        ${resources.map((item) => `<tr><td><details><summary>${escapeHtml(item.title)}</summary>
          <p>${escapeHtml(counts(item.origins, { beichen: "北辰中枢（AI）发起", workbench: "对话工作台发起", unknown: "未知来源" }) || "暂未收到来源信息")}</p>
          <p>无请求归属 ${escapeHtml(item.usage_coverage.not_attributed)} / ${escapeHtml(item.usage_coverage.total)}；
          已确认边界 ${escapeHtml(item.usage_coverage.complete_boundary)}；部分边界 ${escapeHtml(item.usage_coverage.partial_boundary)}；
          组合调用 ${escapeHtml(item.composite_invocations)}；审核请求 ${escapeHtml(item.review_requests)}</p>
          ${(item.observed_routes || []).map((route) => `<p>${escapeHtml(route.channel_ref || "渠道未报告")} / ${escapeHtml(route.model_ref || "模型未报告")}：${escapeHtml(route.request_count)}</p>`).join("")}
          ${(item.statistics.versions || []).map((v) => `<p>${escapeHtml(v.version_first_seen === null ? "版本未知" : `接纳顺序 ${v.version_first_seen}`)}：
            保留 ${escapeHtml(v.retained_count)}，请求样本 ${escapeHtml(v.request_sample_count)}，完整用量 ${escapeHtml(v.complete_usage_count)} / ${escapeHtml(v.terminal_count)}；
            请求均值 ${escapeHtml(optional(v.mean_observed_requests))}，实际 Token 均值 ${escapeHtml(optional(v.mean_actual_total_tokens))}
            ${v.version ? `<code title="${escapeHtml(v.version)}">${escapeHtml(v.version.slice(0, 10))}</code>` : ""}</p>`).join("")}
          ${(item.version_changes || []).map((v) => `<p>${escapeHtml(sequenceMetricLabels[v.metric] || v.metric)} ${escapeHtml(v.old_mean)} → ${escapeHtml(v.new_mean)}；
            样本 ${escapeHtml(v.old_terminal_count)} / ${escapeHtml(v.new_terminal_count)}</p>`).join("")}
          ${(item.alerts || []).map((alert) => `<p>${escapeHtml(label[alert.type] || alert.type)}
            ${escapeHtml(alert.threshold === null ? "" : `${alert.measured} / ${alert.threshold}`)} · <code>${escapeHtml(alert.invocation_id)}</code></p>`).join("")}
          ${(item.recent_calls || []).length ? `<h4>最近调用</h4><ol>${item.recent_calls.map((call) => `<li>
            <code>${escapeHtml(call.invocation_id)}</code> · ${escapeHtml(outcomes[call.outcome] || call.outcome)}
            ${call.attribution === "composite" ? " · 组合" : call.request_coverage === "partial" ? " · 部分证据" : ""}<br>
            请求 ${escapeHtml(optional(call.observed_requests))} · 输入 ${escapeHtml(token(call.token_totals.actual_input_tokens))}
            · 输出 ${escapeHtml(token(call.token_totals.actual_output_tokens))} · 合计 ${escapeHtml(token(call.token_totals.actual_total_tokens))}
            ${call.elapsed_ms == null ? "" : ` · ${escapeHtml(call.elapsed_ms)} ms`}
            ${call.artifact_refs?.length ? `<br>产物 <code>${escapeHtml(call.artifact_refs.join(" · "))}</code>` : ""}
            ${call.error_codes.length ? `<br><code>${escapeHtml(call.error_codes.join(" · "))}</code>` : ""}</li>`).join("")}</ol>` : ""}
          </details></td><td data-label="调用结果">${escapeHtml(counts(item.outcomes, outcomes) || "未观测")}</td>
          <td data-label="已观测尝试">${escapeHtml(item.attempts || "未观测")}</td>
          <td data-label="可归属请求">${escapeHtml(item.recorded_requests ?? "未观测")}</td>
          <td data-label="实际 Token">${escapeHtml(item.actual_total_tokens.known_sum ?? "未报告")}</td>
          <td data-label="提醒">${escapeHtml([...new Set((item.alerts || []).map((alert) => label[alert.type] || alert.type))].join("、") || "无")}</td></tr>`).join("")}</tbody></table></div>` : "";
      body.innerHTML = `<section data-monitor-panel="records">${categories.length ? `<p>${categories.map(([kind, count]) => escapeHtml(`${label[kind] || kind} ${count}`)).join(" · ")}</p>` : ""}${table}
        ${resources.length ? `<p class="muted">未知用量不计为零；不同执行环境不作质量排名。</p>` : ""}</section>
        <section data-monitor-panel="links" hidden>${value.causal_links?.length ? `<ul class="sequenceMonitorLinks">${value.causal_links.map((edge) =>
          `<li><strong>${escapeHtml(edge.from)}</strong><span>${escapeHtml(edge.relation === "nested" ? "调用" : "交接")} →</span><strong>
            ${escapeHtml(edge.to)}</strong><span>${escapeHtml(edge.observed_count)} 次</span></li>`).join("")}</ul>` : "<p>本页没有可见的原始关联证据</p>"}</section>
        <div class="settings-actions"><button type="button" data-monitor-previous ${offset ? "" : "disabled"}>上一页</button>
          <button type="button" data-monitor-next ${value.page.next_offset === null ? "disabled" : ""}>下一页</button></div>
        ${harness === "beichen" ? `<details><summary>预警阈值</summary><form data-monitor-rules class="settings-group-body">
          ${Object.entries(rules).map(([key, name]) => `<label class="settings-field"><span>${name}</span><input name="${key}" type="number"
            min="${key.startsWith("relative") ? 0.01 : 1}" step="${key.startsWith("relative") ? 0.01 : 1}"
            max="${key.startsWith("relative") ? 100 : key === "minimum_samples" ? 30 : 1000000000}"
            value="${escapeHtml(value.rules[key] ?? "")}" ${["minimum_samples","error_threshold"].includes(key) ? "required" : ""}></label>`).join("")}
          <button type="submit" class="primary">保存阈值</button></form></details>
          <details><summary>调用环境可用性</summary><div class="settings-table-scroll"><table><thead><tr><th>资源</th><th>默认提供给北辰中枢（AI）</th><th>允许对话工作台借用</th></tr></thead><tbody>
            ${(value.management || []).map((item, index) => `<tr><td>${escapeHtml(item.title)}</td>${["beichen", "workbench"].map((kind) =>
              `<td><input type="checkbox" aria-label="${escapeHtml(`${item.title} ${kind === "beichen" ? "北辰中枢（AI）" : "对话工作台"}`)}"
                data-monitor-resource="${index}" data-monitor-kind="${kind}" ${item.flags[kind] ? "checked" : ""}
                ${kind === "workbench" && item.workbench_support === "forbidden" ? 'disabled title="仅北辰中枢（AI）可用"' : ""}>
                ${kind === "workbench" && item.workbench_support === "unavailable" ? '<small>无借用接口</small>' : ""}</td>`).join("")}</tr>`).join("")}
          </tbody></table></div></details>` : ""}`;
      updatePane();
      const move = (next) => { offset = next; expected = value.expected; void render(); };
      body.querySelector("[data-monitor-previous]").onclick = () => move(Math.max(0, offset - value.page.limit));
      body.querySelector("[data-monitor-next]").onclick = () => {
        if (value.page.next_offset !== null) move(value.page.next_offset);
      };
      const mutate = async (payload, formControls) => {
        if (editing) return;
        editing = true;
        formControls.forEach((el) => { el.disabled = true; });
        try {
          await call(payload);
          if (isCurrent()) { expected = null; offset = 0; await render(); }
        } catch {
          if (isCurrent()) {
            expected = null; offset = 0; await render();
            status.textContent = "更改未确认，已重新读取当前设置";
          }
        } finally {
          editing = false;
          formControls.forEach((el) => { el.disabled = false; });
        }
      };
      const form = body.querySelector("[data-monitor-rules]");
      if (form) form.onsubmit = (event) => {
        event.preventDefault();
        const next = Object.fromEntries(Object.keys(rules).map((key) => {
          const input = form.elements.namedItem(key);
          return [key, input.value === "" ? null : input.valueAsNumber];
        }));
        void mutate({ action: "apply_rules", operation_id: id(), expected_revision: value.rules_revision, rules: next },
          [...form.elements]);
      };
      const switches = [...body.querySelectorAll("[data-monitor-resource]:enabled")];
      switches.forEach((input) => input.onchange = () => {
        const item = value.management[Number(input.dataset.monitorResource)];
        void mutate({ action: "set_caller_access", operation_id: id(), expected_revision: value.availability_revision,
          target: item.target, changed_field: input.dataset.monitorKind,
          flags: { ...item.flags, [input.dataset.monitorKind]: input.checked } }, switches);
      });
    } catch {
      if (isCurrent() && attempt === refresh) {
        status.textContent = expected === null ? "监控不可用" : "资源状态已变更";
        const retry = document.createElement("button");
        retry.type = "button"; retry.textContent = "刷新";
        retry.onclick = () => { offset = 0; expected = null; void render(); };
        body.appendChild(retry);
      }
    }
  };
  harnessField.onchange = () => { harness = harnessField.value; offset = 0; expected = null; void render(); };
  viewField.onchange = () => { view = viewField.value; offset = 0; expected = null; void render(); };
  await render();
}
