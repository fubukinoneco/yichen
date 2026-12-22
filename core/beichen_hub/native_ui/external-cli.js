const externalCliEndpoint = "/api/llm/external-cli";
const externalCliIds = ["codex", "antigravity", "claude_code"];
const externalCliSettingFields = ["enabled", "model", "effort"];
const externalCliEffortText = { minimal: "极低", low: "低", medium: "中", high: "高", xhigh: "极高", max: "最高" };
const externalCliModel = /^[A-Za-z0-9][A-Za-z0-9_./:@-]{0,95}$/u;

function checkedExternalCliSnapshot(value) {
  if (!Number.isSafeInteger(value?.revision) || value.revision < 0 || !Array.isArray(value.agents)
      || value.agents.length !== externalCliIds.length) throw new Error("external_cli_bad_receipt");
  for (const id of externalCliIds) {
    const matches = value.agents.filter(row => row?.id === id);
    const row = matches[0];
    if (matches.length !== 1 || typeof row.installed !== "boolean" || typeof row.enabled !== "boolean"
        || typeof row.label !== "string" || typeof row.model !== "string" || (row.model && !externalCliModel.test(row.model))
        || !Array.isArray(row.efforts) || !row.efforts.every(effort => Object.hasOwn(externalCliEffortText, effort))
        || (row.effort !== "" && !row.efforts.includes(row.effort))) throw new Error("external_cli_bad_receipt");
  }
  return value;
}

async function loadExternalCliSettings() {
  const scope = captureSettingsView();
  const draft = new Map();
  let snapshot = null, busy = false, reconcile = false, notice = "", failed = false;
  const isDirty = () => [...draft].some(([id, setting]) => {
    const row = snapshot?.agents.find(item => item.id === id);
    return row && externalCliSettingFields.some(field => row[field] !== setting[field]);
  });
  scope.onBeforeLeave(() => reconcile || isDirty()
    ? { kind: "confirm", message: "离开会放弃尚未保存的 CLI 设置，是否继续？" } : null);
  app.innerHTML = `<div class="pageShell v3ModelPage"><header class="settings-page-actions"><div class="v3RefreshToolbar">
    <button type="button" id="externalCliRefresh" class="secondary iconButton settings-icon-button" title="检查本机安装" aria-label="检查本机安装">${memeIcon("refresh")}</button>
    </div></header><section class="settings-group channelWorkspace" aria-label="接入命令行助手（CLI）">
      <header class="settings-group-head"><h3>接入命令行助手（CLI）</h3></header>
      <div class="settings-group-body"><div class="status" role="status" aria-live="polite" id="externalCliNotice"></div><div id="externalCliAgents"></div></div>
    </section></div>`;
  const shell = byId("externalCliAgents"), refresh = byId("externalCliRefresh"), status = byId("externalCliNotice");
  const setNotice = (message, error = false) => { notice = message; failed = error; };
  const update = () => {
    refresh.disabled = busy;
    shell.setAttribute("aria-busy", String(busy));
    status.textContent = notice;
    status.className = "status" + (failed ? " error" : "");
    for (const form of shell.querySelectorAll("[data-external-cli-agent]")) {
      const row = snapshot.agents.find(item => item.id === form.dataset.externalCliAgent);
      const setting = draft.get(row.id) ?? row;
      for (const control of form.querySelectorAll("input,select,button")) control.disabled = busy || reconcile;
      form.elements.enabled.disabled ||= !row.installed && !row.enabled;
      form.elements.login.disabled ||= !row.installed;
      form.elements.save.disabled ||= (setting.enabled && !row.enabled && !row.installed)
        || (setting.model && !externalCliModel.test(setting.model))
        || externalCliSettingFields.every(field => setting[field] === row[field]);
    }
  };
  const render = () => {
    shell.innerHTML = snapshot ? snapshot.agents.map(row => {
      const setting = draft.get(row.id) ?? row;
      return `<section class="settings-group"><header class="settings-group-head"><h4>${escapeHtml(row.label)}</h4>
        <span class="settings-status">${row.installed ? "已检测到安装" : "未安装，请先安装官方 CLI"}</span></header>
        <form class="settings-group-body" data-external-cli-agent="${row.id}"><div class="settings-field-grid">
          <label class="settings-field" data-wide="true"><span><input type="checkbox" name="enabled" ${setting.enabled ? "checked" : ""}> 允许使用此助手</span></label>
          <label class="settings-field"><span>模型</span><input name="model" maxlength="96" value="${escapeHtml(setting.model)}" autocomplete="off" spellcheck="false" placeholder="官方默认"></label>
          <label class="settings-field"><span>推理强度</span><select name="effort"><option value="">官方默认</option>
            ${row.efforts.map(effort => `<option value="${effort}" ${setting.effort === effort ? "selected" : ""}>${externalCliEffortText[effort]}</option>`).join("")}</select></label>
        </div><div class="settings-actions"><button name="login" type="button" class="secondary settings-button">登录官方账号</button>
          <button name="save" type="submit" class="settings-button">${memeIcon("save")}保存</button></div></form></section>`;
    }).join("") : "";
    for (const form of shell.querySelectorAll("[data-external-cli-agent]")) {
      const id = form.dataset.externalCliAgent;
      form.oninput = () => {
        draft.set(id, { enabled: form.elements.enabled.checked, model: form.elements.model.value,
          effort: form.elements.effort.value });
        update();
      };
      form.onsubmit = event => {
        event.preventDefault();
        const setting = draft.get(id);
        if (!setting || form.elements.save.disabled) return;
        const previous = snapshot.agents.find(row => row.id === id);
        if (setting.enabled && !previous.enabled && !window.confirm(`允许 ${previous.label} 接收所选对话或工具请求的文本？`)) return;
        void apply(id, setting);
      };
      form.elements.login.onclick = () => { if (!form.elements.login.disabled) void login(id); };
    }
    update();
  };
  const failureCode = error => String(error?.message || "").split(":", 1)[0];
  const read = async (explicit = false) => {
    if (busy || !scope.isCurrent()) return;
    busy = true; setNotice("正在检查本机安装…"); update();
    try {
      const next = checkedExternalCliSnapshot(await api(externalCliEndpoint));
      if (!scope.isCurrent()) return;
      if (snapshot && next.revision < snapshot.revision) throw new Error("external_cli_bad_receipt");
      const changed = snapshot && next.revision !== snapshot.revision;
      snapshot = next;
      reconcile = false;
      setNotice(changed && isDirty() ? "设置已变化，未保存的输入已保留，请重新核对。" : explicit ? "已检查本机安装。" : "");
    } catch {
      setNotice("无法读取 CLI 设置，请重新检查。", true);
    } finally {
      busy = false;
      if (scope.isCurrent()) render();
    }
  };
  const apply = async (id, setting) => {
    if (busy || reconcile || !scope.isCurrent()) return;
    const revision = snapshot.revision;
    busy = true; setNotice("正在保存…"); update();
    try {
      const next = checkedExternalCliSnapshot(await api(externalCliEndpoint,
        jsonBody({ cli_id: id, expected_revision: revision, settings: setting })));
      if (!scope.isCurrent()) return;
      const confirmed = next.agents.find(row => row.id === id);
      if (next.revision !== revision + 1 || !externalCliSettingFields.every(field => confirmed[field] === setting[field]))
        throw new Error("external_cli_bad_receipt");
      snapshot = next;
      draft.delete(id);
      setNotice("已保存。");
    } catch (error) {
      const code = failureCode(error);
      reconcile = !["external_cli_not_installed", "external_cli_invalid_settings", "external_cli_isolation_unavailable"].includes(code);
      setNotice(code === "external_cli_not_installed" ? "未找到官方 CLI，请先安装后重新检查。"
        : code === "external_cli_invalid_settings" ? "设置未保存，请核对模型与推理强度。"
        : code === "external_cli_isolation_unavailable" ? "本机 CLI 配置目录无法安全隔离，未保存。"
        : "还不能确认是否已保存。请先重新读取设置，不会自动重复提交。", true);
    } finally {
      busy = false;
      if (scope.isCurrent()) render();
    }
  };
  const login = async id => {
    if (busy || reconcile || !scope.isCurrent()) return;
    busy = true; setNotice("正在打开授权窗口…"); update();
    try {
      const result = await api(externalCliEndpoint + "/login", jsonBody({ cli_id: id }));
      if (result?.login_window_started !== true) throw new Error("external_cli_bad_receipt");
      setNotice("已打开官方登录窗口，尚未验证是否登录成功。");
    } catch (error) {
      const code = failureCode(error);
      setNotice(code === "external_cli_not_installed" ? "未找到官方 CLI，请先安装。"
        : code === "external_cli_busy" ? "此助手的登录窗口或任务仍在运行。"
        : code === "external_cli_isolation_unavailable" ? "本机 CLI 配置目录无法安全隔离，未打开官方登录窗口。"
        : code === "external_cli_login_not_started" ? "官方登录窗口未启动。"
        : "未收到启动回执，请核对本机窗口；不会自动重试。", true);
    } finally {
      busy = false;
      if (scope.isCurrent()) update();
    }
  };
  refresh.onclick = () => { void read(true); };
  await read();
}
