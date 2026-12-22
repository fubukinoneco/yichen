async function preparePersonaAvatar(file, options = {}) {
  const result = await globalThis.YichenAvatarCrop.open(file, {
    ...options, title: "裁剪北辰中枢（AI）的头像", encode: true,
    icon: (name, button) => {
      if (typeof memeIcon === "function" && name !== "minus")
        button.innerHTML = memeIcon({ plus: "plus", reset: "undo", close: "close" }[name]);
      else button.textContent = { minus: "−", plus: "+", reset: "↺", close: "×" }[name];
    },
  });
  if (result === null) return null;
  if (!result.blob || result.blob.size > 1024 * 1024) throw new Error("头像裁剪结果无效。");
  const dataUrl = await new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ""));
    reader.onerror = () => reject(new Error("头像读取失败"));
    reader.readAsDataURL(result.blob);
  });
  if (!dataUrl.startsWith("data:image/png;base64,") || dataUrl.length >= 2 * 1024 * 1024)
    throw new Error("头像裁剪结果编码无效。");
  return { dataUrl, compressed: true, staticFrame: result.staticFrame };
}

let xingshiMigrationUi = { scope: null, operation: null, intent: null, status: null, message: "", busy: false, render: null, rebind: null };

function syncXingshiMigrationScope() {
  const display = typeof xingshiFormalDisplayScope === "undefined" ? null : xingshiFormalDisplayScope;
  const scope = display ? {
    pointer: `yichen.xingshi.migration.pointer:${JSON.stringify([display.person_id, display.personal_workspace_id])}`,
    fence: JSON.stringify([display.person_id, display.personal_workspace_id, display.identity_epoch, display.worker_generation, location.href]),
  } : null;
  if (scope?.fence === xingshiMigrationUi.scope?.fence) return;
  xingshiMigrationUi.authorizationAbort?.abort();
  xingshiMigrationUi.unregisterHostLeave?.();
  const rebind = xingshiMigrationUi.rebind;
  xingshiMigrationUi.render = null;
  document.querySelectorAll("#xingshiMigrationPassword").forEach(input => { input.value = ""; });
  document.querySelectorAll("#xingshiMigrationScopeConfirmed").forEach(input => { input.checked = false; });
  xingshiMigrationUi = { scope, operation: null, intent: null, status: null, message: "", busy: false, render: null, rebind: null };
  if (scope) {
    try {
      const saved = JSON.parse(sessionStorage.getItem(scope.pointer) || "null");
      if (/^[0-9a-f]{64}$/.test(saved?.operation)) xingshiMigrationUi.operation = saved.operation;
      if (["export", "import"].includes(saved?.intent?.kind) && /^[a-zA-Z0-9-]{1,160}$/.test(saved.intent.click_key))
        xingshiMigrationUi.intent = { kind: saved.intent.kind, click_key: saved.intent.click_key };
    } catch (_) { /* Display pointers cannot restore native authorization. */ }
  }
  rebind?.();
}
window.addEventListener("xingshi-formal-display-scope", syncXingshiMigrationScope);
window.addEventListener("xingshi-external-access", () => xingshiMigrationUi.render?.());

function bindXingshiMigrationSettings(host, isCurrent) {
  syncXingshiMigrationScope();
  const ui = xingshiMigrationUi, binding = {};
  ui.binding = binding;
  const find = id => host.querySelector("#xingshiMigration" + id);
  const live = () => ui === xingshiMigrationUi && ui.binding === binding && isCurrent() && find("Settings")?.isConnected;
  const available = embedded && window.parent !== window && ui.scope !== null;
  ui.unregisterHostLeave?.();
  ui.unregisterHostLeave = typeof registerSettingsHostLeaveGuard === "function"
    ? registerSettingsHostLeaveGuard(() => !live() ? null : ui.submitting
      ? { kind: "block", message: "正在提交并核对备份或修补操作。" }
      : find("ScopeConfirmed").checked ? { kind: "confirm", message: "修补确认尚未提交。" } : null)
    : null;
  const persist = () => {
    if (!ui.scope) return;
    try { sessionStorage.setItem(ui.scope.pointer, JSON.stringify({ operation: ui.operation, intent: ui.intent })); }
    catch (_) { /* The native owner, not this pointer, owns effects. */ }
  };
  ui.rebind = () => { if (isCurrent() && find("Settings")?.isConnected) bindXingshiMigrationSettings(host, isCurrent); };
  const label = value => ({ awaiting_confirmation: "等待本机确认", applying: "原工作区正在处理", completed: "已核对原执行结果",
    unknown: "还不能确认结果，不会自动重做", rejected: "未执行，修补方案已被拒绝", expired: "确认已过期", source_closed: "参考备份已关闭",
    row_error: "此行未恢复，需核对依赖", rebuild_required: "派生数据需原 owner 重建" }[value] || value || "");
  const checkedProposal = value => value?.status === "completed" && !value.receipt
    ? { ...value, status: "unknown", error_code: "xingshi.repair.receipt_unavailable" } : value;
  const render = () => {
    if (!live()) return;
    const locked = typeof xingshiExternalAccess !== "undefined" && !xingshiExternalAccess.available();
    const exported = ui.status?.kind === "export" && ui.status?.completed === true;
    find("Export").disabled = !available || locked || ui.busy || ["registered", "drafting", "sealing"].includes(ui.status?.phase);
    find("Import").disabled = find("Refresh").disabled = !available || ui.busy;
    find("Save").hidden = !exported || ui.status?.file_available !== true;
    find("Save").disabled = ui.busy || locked;
    find("Close").disabled = ui.busy || !find("Reference").value;
    find("Review").disabled = ui.busy || !find("ProposalSelect").value;
    const proposal = ui.proposal, pending = proposal?.status === "awaiting_confirmation";
    find("Confirmation").hidden = !pending;
    find("Confirm").disabled = ui.busy || !pending || !find("ScopeConfirmed").checked;
    find("ProposalState").textContent = proposal ? label(proposal.status) + (proposal.error_code ? " · " + proposal.error_code : "") : "";
    find("Candidate").textContent = proposal ? JSON.stringify(proposal.candidate || proposal.receipt || {
      proposal_id: proposal.proposal_id, candidate_sha256: proposal.candidate_sha256, status: proposal.status,
    }, null, 2) : "";
    find("State").textContent = ui.message || (!available ? "等待本机身份范围。" : ui.status?.kind === "import"
      ? "旧迁移仅保留状态与回执，不再从此入口替换记忆。"
      : exported ? "加密备份已封存，源工作区未改动。" : ui.status?.phase ? "加密备份状态：" + ui.status.phase : "");
  };
  ui.render = render;
  const perform = async (message, work, submitting = false) => {
    if (!live() || ui.busy || !available) return;
    ui.busy = true; ui.submitting = submitting; ui.message = message; render();
    try { await work(); }
    catch (error) { if (live()) ui.message = "还不能确认操作结果 · " + String(error.message || error).slice(0, 180); }
    finally { ui.busy = false; ui.submitting = false; persist(); render(); }
  };
  const choices = (select, values, key, caption) => {
    const previous = select.value;
    select.replaceChildren(new Option("请选择", ""), ...values.map(value => new Option(caption(value), value[key])));
    if (values.some(value => value[key] === previous)) select.value = previous;
  };
  const refresh = async () => {
    const [references, proposals] = await Promise.all([
      xingshiFormalHostRequest("backup_reference", { action: "list" }),
      xingshiFormalHostRequest("repair_proposals", {}),
    ]);
    if (!live()) return;
    choices(find("Reference"), references.references || [], "reference_id",
      value => value.reference_id.slice(0, 12) + " · " + value.material_count + " 项");
    choices(find("ProposalSelect"), proposals.proposals || [], "proposal_id",
      value => value.proposal_id.slice(0, 18) + " · " + label(value.status));
    if (ui.operation) ui.status = await xingshiFormalHostRequest("migration_status", { operation_id: ui.operation });
    ui.message = references.references?.length ? "参考备份已解密，未修改当前记忆。" : "";
  };
  const review = async () => {
    const id = find("ProposalSelect").value;
    if (!id) return;
    ui.proposal = checkedProposal(await xingshiFormalHostRequest("repair_owner", { action: "proposal_status", proposal_id: id }));
    if (live()) find("ScopeConfirmed").checked = false;
  };
  find("Reference").onchange = render;
  find("ProposalSelect").onchange = render;
  find("Import").onclick = () => perform("正在选择并解密参考备份…", async () => {
    const result = await xingshiFormalHostRequest("backup_reference_open", {});
    await refresh();
    if (live()) { find("Reference").value = result.reference.reference_id; ui.message = "参考备份已打开，未导入或替换当前数据。"; }
  }, true);
  find("Close").onclick = () => perform("正在关闭参考备份…", async () => {
    const result = await xingshiFormalHostRequest("backup_reference", { action: "close", reference_id: find("Reference").value });
    await refresh(); ui.proposal = null;
    ui.message = result.cleanup_complete === true ? "参考备份已关闭，依赖它的未确认提案已失效。" : "参考备份已关闭，但还不能确认解密后的临时文件是否已清理。";
  }, true);
  find("Refresh").onclick = () => perform("正在读取原生状态...", refresh);
  find("Review").onclick = () => perform("正在读取修补内容…", review);
  find("ScopeConfirmed").onchange = render;
  find("Confirm").onclick = () => perform("正在核对已审阅的修补方案…", async () => {
    const proposal = ui.proposal;
    if (proposal?.status !== "awaiting_confirmation" || !find("ScopeConfirmed").checked) return;
    let password = "", actor_person_id;
    try {
      if (proposal.kind === "maintenance") {
        const frozen = proposal.candidate?.owner_request;
        if (!frozen) throw new Error("xingshi.repair.invalid_candidate");
        ui.authorizationAbort = new AbortController();
        const authorization = await requestProtectedSave("确认正式记忆修补", {
          initialReason: frozen.reason, includeActor: true, initialActorPersonId: frozen.actor_person_id,
          confirmLabel: frozen.action === "tombstone" ? "确认作废" : "确认修补",
          warning: "只执行你刚核对的修补方案。如果原始数据的版本已变化，本次操作会停止，需重新核对；不会自动按新版本批准。",
          signal: ui.authorizationAbort.signal,
        });
        if (authorization.reason !== frozen.reason) throw new Error("理由已变化，请提交新候选后重新核对。");
        actor_person_id = authorization.actorPersonId;
        password = authorization.password;
      }
      if (!live()) return;
      ui.proposal = checkedProposal(await xingshiFormalHostRequest("repair_confirm", {
        proposal_id: proposal.proposal_id, candidate_sha256: proposal.candidate_sha256,
        ...(actor_person_id ? { actor_person_id } : {}), ...(password ? { password } : {}),
      }));
      ui.message = label(ui.proposal.status);
    } finally { password = ""; ui.authorizationAbort = null; if (live()) find("ScopeConfirmed").checked = false; }
  }, true);
  find("Export").onclick = () => perform("正在提交加密备份准备...", async () => {
    if (!ui.intent || ui.intent.kind !== "export" || ui.status?.completed || ui.status?.phase === "quarantined")
      ui.intent = { kind: "export", click_key: "backup-" + crypto.randomUUID().replaceAll("-", "") };
    persist();
    const value = await xingshiFormalHostRequest("migration_export", { click_key: ui.intent.click_key });
    ui.operation = value.operation_id; ui.status = { ...value, kind: "export" }; await refresh();
  }, true);
  find("Save").onclick = () => perform("正在另存加密备份...", async () => {
    const result = await xingshiFormalHostRequest("migration_save", { operation_id: ui.operation });
    ui.message = result.saved === true ? "已另存 · " + result.display_name : result.cancelled ? "已取消另存。" : "另存结果待查。";
  }, true);
  render();
  if (available) void perform("正在读取参考备份与提案…", refresh);
}
async function loadHub(host = app, isCurrent = () => true) {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  const parentIsCurrent = isCurrent;
  isCurrent = () => viewScope.isCurrent() && parentIsCurrent();
  let dirty = false, personaSaving = false;
  viewScope.onBeforeLeave(() => personaSaving ? { kind: "block", message: "正在提交并核对基础人格，请等待结果后再离开。" }
    : dirty ? { kind: "confirm", message: "离开将放弃未保存的基础人格，是否继续？" } : null);
  const isBasicPersonaRevision = (revision) =>
    typeof revision === "string" && revision.length === 64 && /^[0-9a-f]{64}$/.test(revision);
  let value = await api("/api/hub/settings?include_prompt_preview=false");
  if (!isCurrent()) return;
  const persona = value.persona;
  const appearance = value.appearance || {};
  const avatarDataUrl = appearance.avatar_data_url || null;
  host.innerHTML = `<div class="hubSettingsForm basicPersonaForm"><header class="settings-page-actions"></header>
    <section class="settings-group hubIdentityCard">
      <div class="hubIdentityAvatarSlot"><span id="avatarPlaceholder" class="hubIdentityAvatar hubIdentityAvatarPlaceholder" role="img" aria-label="尚未设置头像" ${avatarDataUrl ? "hidden" : ""}>${escapeHtml(Array.from(appearance.ai_name || "北辰")[0])}</span>
      <img id="avatarPreview" class="hubIdentityAvatar" alt="AI 头像预览" ${avatarDataUrl ? `src="${escapeHtml(avatarDataUrl)}"` : "hidden"}></div>
      <div class="hubIdentityFields">
        <div><h3>AI 形象与名称</h3></div>
        <label class="settings-field"><span>AI 名称</span><input id="aiName" maxlength="32" value="${escapeHtml(
          appearance.ai_name || "北辰中枢",
        )}"><small>用于对话中的称呼；主人格保留 <code>&#123;&#123;ASSISTANT_NAME&#125;&#125;</code> 时，只在实际提示词渲染时替换，保存原文不变。</small></label>
        <div class="hubIdentityActions">
          <label class="filePick"><input id="avatarFile" type="file" accept="image/png,image/jpeg,image/webp,image/gif"><span>更换头像</span></label>
          <button id="clearAvatar" class="secondary" type="button">清除头像</button>
        </div>
      </div>
    </section>
    <section class="settings-group"><header class="settings-group-head"><h3>主人格提示词</h3></header>
      <textarea id="personality" aria-label="主人格提示词" class="settingsLargeText" maxlength="32768">${escapeHtml(persona.personality || "")}</textarea></section>
    <section class="settings-group"><header class="settings-group-head"><h3>工作状态</h3><button id="addMode" class="secondary" type="button">新增工作状态</button></header>
      <label class="settings-field"><span>当前工作状态</span><select id="activeWorkModeTarget" disabled></select><small id="activeWorkModeState" role="status">正在读取当前工作状态...</small></label>
      <div id="workModes" class="workModeTable"></div></section>
    <section id="personaCoreAdmin" class="settings-group personaCoreAdmin" aria-labelledby="personaCoreAdminTitle"></section>
    <section id="personaPromptDisplay" class="settings-group personaPromptDisplay">
      <header><h3>人格提示词展示</h3><button id="refreshPersonaPrompt" class="secondary" type="button" title="刷新提示词" aria-label="刷新提示词">&#8635;</button></header>
      <div class="settings-field-grid"><label class="settings-field"><span>来源</span><select id="promptSource"><option value="configuration">按当前设置预览</option><option value="latest">上次实际发送的内容</option></select></label>
      <label class="settings-field"><span>工作状态</span><select id="promptWorkMode"></select></label></div>
      <p id="promptMetadata" class="muted" role="status"></p>
      <textarea id="personaPromptContent" aria-label="人格提示词展示" class="settingsLargeText" readonly></textarea>
      <div id="promptTokenInfo" class="summaryGrid"></div></section>
    <footer class="settings-savebar"><button id="saveBasicPersona" type="button">保存基础人格</button><div id="state" class="status" role="status"></div></footer><div id="personaSaveHost"></div></div>`;
  const workModes = byId("workModes");
  const modeRow = (item, isNew = false) =>
    `<div class="workModeRow"><input aria-label="工作状态 ID" class="modeId" type="number" min="1" max="65535" ${isNew ? "" : "readonly"} value="${escapeHtml(
      item.mode_id,
    )}"><input aria-label="工作状态名称" class="modeTitle" maxlength="128" value="${escapeHtml(
      item.title,
    )}"><textarea aria-label="工作状态提示词" class="modePrompt" maxlength="32768">${escapeHtml(
      item.prompt || "",
    )}</textarea></div>`;
  workModes.innerHTML =
    '<div class="workModeHeader"><span>ID</span><span>名称</span><span>工作状态提示词</span></div>' +
    (persona.work_modes || []).map((item) => modeRow(item)).join("");
  host.querySelectorAll("#aiName,#personality,#activeWorkModeTarget,#workModes input,#workModes textarea")
    .forEach(control => control.addEventListener?.("input", () => { dirty = true; }));
  workModes.addEventListener?.("input", () => { dirty = true; });
  const pendingCandidates = new Map();
  viewScope.onBeforeHostLeave?.(() => pendingCandidates.size
    ? { kind: "confirm", message: "基础人格仍有保存结果待核对。" } : null);
  const fieldError = (field, message) => {
    field?.setAttribute("aria-invalid", "true");
    field?.focus();
    throw new Error(message);
  };
  const explainError = (error) => {
    const code = String(error.message || error);
    if (/base_revision_mismatch/.test(code))
      return "当前配置已被其他操作修改，本次未保存。草稿保留，请核对后重新编辑，不会自动覆盖最新配置。";
    if (/context_scope_mismatch/.test(code)) return "当前会话范围已变化，本次未保存。";
    if (/password_invalid|credential_invalid|password_verification_failed|governance_credential.authentication_failed/.test(code))
      return "身份验证失败：密码不正确，本次未保存。";
    if (/governance_credential\.(forbidden|credential_locked|credential_revoked|not_registered)/.test(code))
      return "身份验证失败：所选核心管理员无权保存或凭证不可用，本次未保存。";
    if (/candidate_storage_unavailable/.test(code)) return "候选存储不可用，无法完成此步骤。";
    if (/candidate_too_large/.test(code)) return "基础人格候选过大，请缩小头像或提示词内容。";
    if (/active_work_mode_delete_forbidden|active_work_modes_change_forbidden/.test(code))
      return "工作状态：不能删除其他会话仍在使用的状态或越权修改其选择。";
    if (/capability_switch_change_forbidden/.test(code)) return "运行能力开关不属于基础人格保存范围。";
    if (/content_apply_unavailable/.test(code)) return "配置应用或持久化步骤中断，保存结果尚未确认；请保留提案编号查询，不要重复提交。";
    if (/content_apply_failed/.test(code)) return "配置应用步骤失败，回执未提供更具体原因；请保留提案编号核对结果。";
    if (/persona_fence_release_failed/.test(code)) return "配置提交后的并发保护释放未确认，请查询提案结果。";
    if (/proposal_state\./.test(code)) {
      const state = code.split(".").at(-1);
      return "提案当前状态为 " + state + (/failed|blocked|rejected/.test(state)
        ? "，历史回执未记录具体失败原因；不会猜测或重复提交。" : "，尚未确认应用；不会重复身份验证。");
    }
    const invalid = code.match(/candidate_input_invalid\.(.+)\.([a-z_]+)$/);
    if (invalid) {
      const path = invalid[1].replace(/^basic_persona\./, "");
      const mode = path.match(/^work_modes\.(\d+)\.(mode_id|title|prompt)$/);
      const fields = { "appearance.ai_name": ["AI 名称", byId("aiName")],
        "appearance.avatar_data_url": ["AI 头像", byId("avatarFile")],
        personality: ["主人格提示词", byId("personality")],
        "work_mode_selection.mode_id": ["当前工作状态", selection],
        "work_mode_selection.scope_key": ["当前会话范围", selection],
        expected_base_revision: ["基础人格版本", null] };
      const suffix = { mode_id: "编号", title: "名称", prompt: "提示词" };
      const row = mode && Array.from(workModes.querySelectorAll(".workModeRow"))[Number(mode[1])];
      const field = mode ? ["工作状态第 " + (Number(mode[1]) + 1) + " 行的" + suffix[mode[2]],
        row?.querySelector({ mode_id: ".modeId", title: ".modeTitle", prompt: ".modePrompt" }[mode[2]])] : fields[path];
      field?.[1]?.setAttribute("aria-invalid", "true");
        const reasons = { string_too_long: "内容过长", string_too_short: "内容不能为空",
        missing: "缺少此字段", int_parsing: "必须为整数", greater_than: "数值太小",
        less_than_equal: "数值超出上限", value_error: "内容无效", extra_forbidden: "包含不支持的字段",
        avatar_data_url_invalid: "图片格式不受支持", avatar_base64_invalid: "图片编码无效", avatar_too_large: "图片超过 1MB" };
      return (field?.[0] || "基础人格字段 " + path) + "：" + (reasons[invalid[2]] || "格式无效") + "，本次未保存。";
    }
    return "操作未完成（" + (/^[a-zA-Z0-9_.-]+$/.test(code) ? code : "响应不可用") + "）。";
  };
  const hostRequest = (action, payload = {}) =>
    beichenGovernanceHostRequest(action, payload);
  const promptDisplay = bindPersonaPromptDisplay(persona.work_modes || [], isCurrent);
  let workModeScope = null;
  const selection = byId("activeWorkModeTarget");
  const selectionState = byId("activeWorkModeState");
  const syncWorkModeOptions = () => {
    const selected = selection.value;
    selection.innerHTML = Array.from(workModes.querySelectorAll(".workModeRow"))
      .map((row) => {
        const id = row.querySelector(".modeId").value;
        const title = row.querySelector(".modeTitle").value;
        return `<option value="${escapeHtml(id)}">${escapeHtml(id)} · ${escapeHtml(title)}</option>`;
      }).join("");
    selection.value = selected;
  };
  workModes.oninput = syncWorkModeOptions;
  const loadCurrentWorkMode = async () => {
    try {
      if (!embedded || window.parent === window)
        throw new Error("请在已登录的易辰桌面中编辑当前工作状态。");
      const current = await beichenSettingsHostRequest("work_mode_read", {});
      if (!isCurrent() || !selection.isConnected) return;
      const target = Number(current.target_work_mode_id);
      if (typeof current.scope_key !== "string" || !current.scope_key ||
          !Number.isSafeInteger(target) || target < 1 ||
          !(persona.work_modes || []).some((item) => Number(item.mode_id) === target))
        throw new Error("当前工作状态回读无效，暂不能保存基础人格。");
      workModeScope = current.scope_key;
      syncWorkModeOptions();
      selection.value = String(target);
      selection.disabled = false;
      selectionState.textContent = "";
    } catch (error) {
      if (isCurrent() && selectionState.isConnected)
        selectionState.textContent = error.message || String(error);
    }
  };
  const saveDraft = async (candidate, label, onApplied) => {
    const modalHost = byId("personaSaveHost"),
      state = byId("state");
    if (modalHost.children.length) return;
    modalHost.innerHTML = `<dialog id="personaSaveDialog" class="xModal small personaSaveDialog settings-dialog" aria-labelledby="personaSaveTitle">
      <h3 id="personaSaveTitle">验证管理员密码并直接保存：${escapeHtml(label)}</h3>
      <p>本次提交不等待常规投票。通过验证后尝试按草稿保存，请以保存结果为准。</p>
      <label>当前核心管理员<select id="personaSaveVoter"><option value="">正在读取...</option></select></label>
      <label>登录 / 核心管理员密码<input id="personaSavePassword" type="password" autocomplete="current-password"></label>
      <div id="personaSaveError" class="status" role="alert"></div>
      <button id="reviewPersonaConflict" class="secondary" type="button" hidden>核对最新配置</button>
      <textarea id="personaConflictDetails" class="settingsLargeText" aria-label="最新配置与当前草稿差异" readonly hidden></textarea>
      <button id="acceptPersonaRevision" class="secondary" type="button" hidden>保留我的草稿，按新版继续</button>
      <div class="settings-actions"><button id="confirmPersonaSave" type="button" disabled>验证密码并保存</button><button id="cancelPersonaSave" class="secondary" type="button">取消</button></div></dialog>`;
    const dialog = byId("personaSaveDialog"),
      password = byId("personaSavePassword"),
      voter = byId("personaSaveVoter");
    const confirmButton = byId("confirmPersonaSave"),
      cancelButton = byId("cancelPersonaSave"),
      errorHost = byId("personaSaveError");
    let key = JSON.stringify(candidate), reviewed = null;
    const reviewButton = byId("reviewPersonaConflict"), acceptRevision = byId("acceptPersonaRevision"),
      conflictDetails = byId("personaConflictDetails");
    let saving = false, applied = false, lastOutcome = pendingCandidates.get(key)?.outcome || "";
    const unregisterLeave = viewScope.onBeforeHostLeave?.(() => dialog.open && password.value
      ? { kind: "confirm", message: "保存确认中仍有未提交的输入。" } : null);
    const close = () => {
      unregisterLeave?.();
      password.value = "";
      dialog.close();
      modalHost.innerHTML = "";
    };
    const cancel = () => {
      if (saving) return;
      close();
      state.textContent = lastOutcome || "已取消保存，草稿保留。";
    };
    cancelButton.onclick = cancel;
    dialog.oncancel = (event) => {
      event.preventDefault();
      cancel();
    };
    dialog.showModal();
    password.focus();
    reviewButton.onclick = async () => {
      if (saving) return;
      reviewButton.disabled = true;
      reviewed = null;
      acceptRevision.hidden = true;
      try {
        const latest = await api("/api/hub/settings?include_prompt_preview=false");
        if (!isBasicPersonaRevision(latest.basic_persona_revision))
          throw new Error("basic_persona_revision_unavailable");
        if (!isCurrent() || !dialog.isConnected) return;
        const draft = candidate.basic_persona, differences = [];
        const compare = (name, current, local) => {
          if (current !== local) differences.push(name + "\n最新配置：" + (current ?? "未设置") + "\n当前草稿：" + (local ?? "未设置"));
        };
        compare("AI 名称", latest.appearance?.ai_name, draft.appearance.ai_name);
        if ((latest.appearance?.avatar_data_url || null) !== draft.appearance.avatar_data_url)
          differences.push("AI 头像：最新配置与当前草稿不同，将使用当前草稿头像。");
        compare("主人格提示词", latest.persona?.personality, draft.personality);
        const currentModes = latest.persona?.work_modes || [];
        for (const mode of draft.work_modes) {
          const current = currentModes.find((item) => Number(item.mode_id) === mode.mode_id);
          compare("工作状态 " + mode.mode_id + " 的名称", current?.title, mode.title);
          compare("工作状态 " + mode.mode_id + " 的提示词", current?.prompt, mode.prompt);
        }
        for (const mode of currentModes)
          if (!draft.work_modes.some((item) => item.mode_id === Number(mode.mode_id)))
            differences.push("工作状态 " + mode.mode_id + "（" + mode.title + "）仅存在于最新配置，当前草稿将删除它。");
        compare("当前工作状态", latest.persona?.active_work_modes?.[draft.work_mode_selection.scope_key], draft.work_mode_selection.mode_id);
        conflictDetails.value = "最新版本：" + latest.basic_persona_revision + "。按新版继续只更新版本号，不会合并内容，也不会保存草稿。再次确认保存时会使用你的草稿，请先检查以下差异。\n\n" +
          (differences.join("\n\n") || "基础人格内容与当前草稿相同，仅版本号发生变化。");
        conflictDetails.hidden = false;
        reviewed = latest;
        acceptRevision.hidden = false;
      } catch (error) {
        errorHost.textContent = "读取冲突详情失败：" + explainError(error) + " 未更改版本号，当前输入仍保留。";
      } finally {
        reviewButton.disabled = false;
      }
    };
    acceptRevision.onclick = () => {
      if (!reviewed || saving) return;
      value = reviewed;
      candidate.basic_persona.expected_base_revision = reviewed.basic_persona_revision;
      key = JSON.stringify(candidate);
      applied = false;
      password.value = "";
      reviewed = null;
      reviewButton.hidden = acceptRevision.hidden = conflictDetails.hidden = true;
      lastOutcome = "只更新了版本号，尚未保存，草稿不变。再次输入密码并确认时会按你的草稿保存。";
      errorHost.textContent = lastOutcome;
      confirmButton.textContent = "验证密码并保存";
      password.focus();
    };
    confirmButton.onclick = async () => {
      if (saving) return;
      const previous = pendingCandidates.get(key);
      applied = Boolean(previous?.applied);
      if (previous?.unknownCreate) {
        password.value = "";
        errorHost.textContent = "候选创建结果尚未确认，未获得提案编号；不会重复创建。请先核对治理记录。当前输入仍保留。";
        return;
      }
      if (!previous && (!voter.value || !password.value)) {
        errorHost.textContent = "请选择当前核心管理员并输入密码。";
        return;
      }
      let stage = previous ? "查询提案" : "创建候选";
      let proposalId = previous?.proposal_id;
      try {
        saving = true;
        personaSaving = true;
        confirmButton.disabled = true;
        cancelButton.disabled = true;
        errorHost.textContent = "正在验证并保存...";
        let proposal = previous, failureCode = null, adopted = false;
        if (proposal) {
          const detail = await hostRequest("proposal_get", {
            proposal_id: proposal.proposal_id,
          });
          proposal = detail.proposal || detail;
          failureCode = detail.failure_code || previous.observedApplyFailure;
        } else {
          proposal = await hostRequest("proposal_create", candidate);
        }
        if (!proposal || typeof proposal.proposal_id !== "string")
          throw new Error("beichen.governance.proposal_response_invalid");
        proposalId = proposal.proposal_id;
        pendingCandidates.set(key, proposal);
        if (proposal.state === "pending") {
          if (!voter.value || !password.value) {
            errorHost.textContent = "提案 " + proposalId + " 尚未提交，请选择核心管理员并输入密码后重试。当前输入仍保留。";
            return;
          }
          stage = "验证身份并提交";
          proposal = await hostRequest("credential_override_adopt", {
            voter_person_id: voter.value,
            password: password.value,
            proposal_id: proposal.proposal_id,
          });
          adopted = true;
        }
        if (adopted && proposal.state !== "applied") {
          stage = "查询失败原因";
          const detail = await hostRequest("proposal_get", { proposal_id: proposalId });
          proposal = detail.proposal || detail;
          failureCode = detail.failure_code;
          pendingCandidates.set(key, proposal);
        }
        if (proposal.state !== "applied" && typeof failureCode === "string" && failureCode)
          throw new Error(failureCode);
        if (proposal.state !== "applied")
          throw new Error("beichen.governance.proposal_state." + String(proposal.state));
        applied = true;
        pendingCandidates.set(key, { ...proposal, applied: true });
        stage = "回读配置";
        const saved = await api("/api/hub/settings?include_prompt_preview=false");
        stage = "核对已提交配置";
        const draft = candidate.basic_persona;
        if (saved.persona?.personality !== draft.personality)
          throw new Error("保存校验失败：主人格未按提交内容回读");
        if (saved.appearance?.ai_name !== draft.appearance.ai_name)
          throw new Error("AI 名称未按提交内容回读");
        if ((saved.appearance?.avatar_data_url || null) !== draft.appearance.avatar_data_url)
          throw new Error("AI 头像未按提交内容回读");
        const savedModes = saved.persona?.work_modes || [];
        if (savedModes.length !== draft.work_modes.length)
          throw new Error("工作状态数量未按提交内容回读");
        for (const mode of draft.work_modes) {
          const savedMode = savedModes.find((item) => Number(item.mode_id) === mode.mode_id);
          if (!savedMode) throw new Error("工作状态 " + mode.mode_id + " 未回读");
          if (savedMode.title !== mode.title) throw new Error("工作状态 " + mode.mode_id + " 的名称未按提交内容回读");
          if (savedMode.prompt !== mode.prompt) throw new Error("工作状态 " + mode.mode_id + " 的提示词未按提交内容回读");
        }
        if (Number(saved.persona?.active_work_modes?.[draft.work_mode_selection.scope_key]) !==
            draft.work_mode_selection.mode_id)
          throw new Error("保存校验失败：当前工作状态未按提交内容回读");
        if (!isCurrent() || !dialog.isConnected) return;
        value = saved;
        dirty = false;
        updateAssistantAppearance(saved.appearance);
        pendingCandidates.delete(key);
        onApplied();
        close();
        state.textContent = label + "已保存并回读确认。";
        promptDisplay.reset(saved.persona?.work_modes || []);
        await promptDisplay.refresh();
      } catch (error) {
        const rawCode = String(error.message || error);
        const code = password.value ? rawCode.replaceAll(password.value, "[redacted]") : rawCode;
        const rejected = /candidate_input_invalid|base_revision_mismatch|context_scope_mismatch|password_invalid|credential_invalid|password_verification_failed|candidate_too_large|governance_credential\.(authentication_failed|forbidden|credential_locked|credential_revoked|not_registered)/.test(code);
        if (/base_revision_mismatch/.test(code)) {
          reviewed = null;
          acceptRevision.hidden = conflictDetails.hidden = true;
          reviewButton.hidden = false;
        }
        if (stage === "创建候选" && !rejected)
          pendingCandidates.set(key, { unknownCreate: true });
        const detail = applied && stage === "核对已提交配置" ? code : explainError(new Error(code));
        lastOutcome = (applied ? "已提交但回读验证失败：" : rejected ? "" : "提交结果尚未确认：") +
          stage + "。" + detail + (proposalId ? " 提案编号：" + proposalId + "。" : "") + " 当前输入仍保留。";
        if (pendingCandidates.has(key))
          pendingCandidates.set(key, { ...pendingCandidates.get(key), outcome: lastOutcome,
            observedApplyFailure: /content_apply_unavailable|content_apply_failed|persona_fence_release_failed/.test(code) ? code : previous?.observedApplyFailure });
        if (isCurrent()) errorHost.textContent = lastOutcome;
        confirmButton.textContent = applied ? "查询保存结果" : proposalId ? "查询并重试保存" : "验证密码并保存";
      } finally {
        password.value = "";
        saving = false;
        personaSaving = false;
        if (confirmButton.isConnected) confirmButton.disabled = false;
        if (cancelButton.isConnected) cancelButton.disabled = false;
      }
    };
    try {
      const response = await hostRequest("core_list", {
        limit: 100,
        offset: 0,
      });
      if (!isCurrent() || !voter.isConnected) return;
      const records = Array.isArray(response)
        ? response
        : response.records || [];
      const active = records.filter((item) => item.status === "active");
      voter.innerHTML =
        (active.length === 1
          ? ""
          : '<option value="">选择当前核心管理员</option>') +
        active
          .map(
            (item) =>
              `<option value="${escapeHtml(item.person_id)}">${escapeHtml(item.person_id)}</option>`,
          )
          .join("");
      confirmButton.disabled = active.length === 0;
      if (!active.length) errorHost.textContent = "当前没有可用的核心管理员。";
    } catch (error) {
      if (isCurrent() && errorHost.isConnected)
        errorHost.textContent = "读取核心管理员失败：" + explainError(error) + " 当前输入仍保留。";
    }
  };
  byId("addMode").onclick = () => {
    dirty = true;
    const ids = new Set(
      Array.from(workModes.querySelectorAll(".modeId")).map((input) =>
        Number(input.value),
      ),
    );
    let modeId = 1;
    while (ids.has(modeId)) modeId++;
    if (modeId > 65535) {
      byId("state").textContent = "没有可用的工作状态编号。";
      return;
    }
    workModes.insertAdjacentHTML(
      "beforeend",
      modeRow(
        { mode_id: modeId, title: "工作状态 " + modeId, prompt: "" },
        true,
      ),
    );
    syncWorkModeOptions();
  };
  let currentAvatar = avatarDataUrl, avatarReadVersion = 0, avatarReading = false, avatarError = "", avatarCropAbort = null;
  viewScope.onBeforeHostLeave?.(() => avatarReading
    ? { kind: "confirm", message: "当前头像选择尚未保存。" } : null);
  viewScope.onCleanup(() => {
    avatarCropAbort?.abort();
    const password = host.querySelector("#personaSavePassword");
    if (password) password.value = "";
  });
  const avatarPreview = () => byId("avatarPreview");
  byId("avatarFile").onchange = async () => {
    const state = byId("state");
    const fileInput = byId("avatarFile");
    const file = fileInput.files && fileInput.files[0];
    if (!file) return;
    const version = ++avatarReadVersion;
    avatarCropAbort?.abort();
    const controller = new AbortController();
    avatarCropAbort = controller;
    avatarReading = true;
    avatarError = "";
    try {
      const prepared = await preparePersonaAvatar(file, { signal: controller.signal, isCurrent });
      if (version !== avatarReadVersion || !isCurrent()) return;
      if (prepared === null) return;
      const { dataUrl, staticFrame } = prepared;
      currentAvatar = dataUrl;
      dirty = true;
      avatarPreview().src = dataUrl;
      avatarPreview().hidden = false;
      byId("avatarPlaceholder").hidden = true;
      state.textContent = staticFrame ? "头像已裁剪为第一帧静态图，保存后生效" : "头像已裁剪，保存后生效";
    } catch (error) {
      if (version === avatarReadVersion && isCurrent()) state.textContent = avatarError = error.message;
    } finally {
      if (version === avatarReadVersion) avatarReading = false;
      if (avatarCropAbort === controller) avatarCropAbort = null;
      if (version === avatarReadVersion && isCurrent()) fileInput.value = "";
    }
  };
  byId("clearAvatar").onclick = () => {
    dirty = true;
    avatarReadVersion++;
    avatarCropAbort?.abort();
    avatarCropAbort = null;
    avatarReading = false;
    avatarError = "";
    currentAvatar = null;
    byId("avatarFile").value = "";
    avatarPreview().removeAttribute("src");
    avatarPreview().hidden = true;
    byId("avatarPlaceholder").hidden = false;
    byId("state").textContent = "头像已清除，保存后生效";
  };
  byId("saveBasicPersona").onclick = async () => {
    const state = byId("state");
    try {
      for (const field of host.querySelectorAll('[aria-invalid="true"]'))
        field.removeAttribute("aria-invalid");
      if (avatarReading || avatarError)
        fieldError(byId("avatarFile"), avatarReading ? "AI 头像仍在读取，请稍后保存。" : avatarError);
      const personality = byId("personality").value;
      const aiName = byId("aiName").value.trim();
      if (!aiName || aiName.length > 32) fieldError(byId("aiName"), "AI 名称：请填写 1–32 个字符。");
      if (!personality.trim() || personality.length > 32768)
        fieldError(byId("personality"), "主人格提示词：不能为空，且不能超过 32768 个字符。");
      const seen = new Set();
      const modes = Array.from(workModes.querySelectorAll(".workModeRow")).map((row, index) => {
        const modeId = Number(row.querySelector(".modeId").value);
        const title = row.querySelector(".modeTitle").value.trim();
        const prompt = row.querySelector(".modePrompt").value;
        if (!Number.isInteger(modeId) || modeId < 1 || modeId > 65535 || seen.has(modeId))
          fieldError(row.querySelector(".modeId"), "工作状态第 " + (index + 1) + " 行的编号：必须为不重复的整数（1–65535）。");
        if (!title || title.length > 128)
          fieldError(row.querySelector(".modeTitle"), "工作状态 " + modeId + " 的名称：请填写 1–128 个字符。");
        if (prompt.length > 32768)
          fieldError(row.querySelector(".modePrompt"), "工作状态 " + modeId + " 的提示词：不能超过 32768 个字符。");
        seen.add(modeId);
        return { mode_id: modeId, title, prompt };
      });
      const revision = value.basic_persona_revision;
      if (!isBasicPersonaRevision(revision))
        throw new Error("基础人格版本不可用，请重新打开页面。");
      if (!workModeScope) await loadCurrentWorkMode();
      const selectedMode = Number(selection.value);
      if (!workModeScope || !Number.isSafeInteger(selectedMode) || !seen.has(selectedMode))
        fieldError(selection, "当前工作状态：未能确认会话范围或所选编号，请先读取有效状态。本次未保存。");
      await saveDraft({
        kind: "persona_update",
        reason: "设置页统一保存基础人格",
        basic_persona: {
          expected_base_revision: revision,
          appearance: {
            ai_name: aiName,
            avatar_data_url: currentAvatar,
          },
          personality,
          work_modes: modes,
          work_mode_selection: { scope_key: workModeScope, mode_id: selectedMode },
        },
      }, "基础人格", () => {
        for (const input of workModes.querySelectorAll(".modeId")) input.readOnly = true;
      });
    } catch (error) {
      if (isCurrent()) state.textContent = error.message;
    }
  };
  await Promise.all([
    promptDisplay.refresh(), loadCurrentWorkMode(),
    loadPersonaCoreAdminSettings(byId("personaCoreAdmin"), isCurrent),
  ]);
  return value;
}

async function loadPersonaCoreAdminSettings(host, isCurrent = () => true) {
  host.innerHTML = `<header class="settings-group-head"><div><h3 id="personaCoreAdminTitle">北辰中枢（AI）的核心管理员权限</h3><p>这项设置只影响该 AI 自身的管理权限，不会切换你的账号，也不会授予该 AI 所有权限。</p></div>
    <button id="refreshPersonaCoreAdmin" class="secondary" type="button" title="刷新权限状态" aria-label="刷新权限状态">&#8635;</button></header>
    <p class="personaCoreWarning" role="note"><strong>AI 人格自我认知与自我迭代的实验性操作，请谨慎对待</strong></p>
    <div class="personaCoreEffects"><div><h4>授权范围</h4><p>在已有治理和工具规则内，允许该 AI 使用核心权限组并参与治理投票。该授权支持受控的自我管理与自我迭代，但不会自动执行修改，也不保证人格改善。</p></div>
    <div><h4>风险与负面影响</h4><p>判断错误、上下文污染或不当建议可能影响后续获准操作；自我迭代不保证正向、稳定或可预测。开启后，新治理提案可能计入该 AI 的投票，改变所需审批人数。</p></div></div>
    <p class="personaCoreBoundary">关闭后不会撤销已有修改，也不会自动恢复旧人格。已有提案仍按发起时的投票规则处理。密码验证、操作确认、数据范围和工具执行限制仍有效，工具自动批准需另行设置。</p>
    <div id="personaCoreAdminCurrent" class="status" role="status">正在读取当前权限状态...</div>
    <label class="toggleOption"><input id="rootSwitchEnabled" type="checkbox" disabled>为北辰中枢（AI）启用核心管理员权限</label>
    <div class="settings-field-grid"><label class="settings-field"><span>根管理员的人物 ID</span><input id="rootSwitchVoterPid" placeholder="PID_..." autocomplete="off"></label>
    <label class="settings-field"><span>根管理员的易辰登录密码</span><input id="rootSwitchPassword" type="password" autocomplete="current-password"></label>
    <label class="settings-field personaCoreReason"><span>操作理由</span><textarea id="rootSwitchReason" maxlength="2000"></textarea></label></div>
    <p class="personaCoreBoundary">仅本套易辰的根管理员可在登录后验证密码并更改，不经过治理投票。这里要求易辰身份，不是 Windows 管理员身份。单独保存此权限，不会提交基础人格草稿。</p>
    <div class="settings-actions"><button id="rootSetBeichenCore" type="button" disabled>保存权限状态</button><div id="rootSetBeichenCoreState" class="status" role="status"></div></div>`;
  const input = byId("rootSwitchEnabled"), button = byId("rootSetBeichenCore");
  const refreshButton = byId("refreshPersonaCoreAdmin"), currentState = byId("personaCoreAdminCurrent");
  const voter = byId("rootSwitchVoterPid"), password = byId("rootSwitchPassword"), reason = byId("rootSwitchReason");
  const state = byId("rootSetBeichenCoreState"), current = () => isCurrent() && host.isConnected;
  let currentEnabled = null, busy = false, draftChanged = false, submitting = false;
  let confirmedVoter = "", confirmedReason = "";
  if (typeof registerSettingsHostLeaveGuard === "function")
    registerSettingsHostLeaveGuard(() => !current() ? null : submitting
      ? { kind: "block", message: "正在提交并核对核心管理员权限。" }
      : draftChanged || voter.value !== confirmedVoter || reason.value !== confirmedReason || password.value
        ? { kind: "confirm", message: "核心管理员权限仍有未保存的输入。" } : null);
  const setBusy = (value) => {
    busy = value;
    if (!current()) return;
    input.disabled = value || currentEnabled === null;
    button.disabled = value || currentEnabled === null || input.checked === currentEnabled;
    for (const field of [refreshButton, voter, password, reason]) field.disabled = value;
  };
  const readStatus = async () => {
    if (!current()) return null;
    const result = await beichenGovernanceHostRequest("beichen_core_status", {});
    if (typeof result?.enabled !== "boolean" || !Number.isSafeInteger(result.governance_revision) || result.governance_revision < 1)
      throw new Error("无法核对北辰中枢（AI）的核心管理员权限状态");
    if (!current()) return null;
    currentEnabled = result.enabled;
    currentState.textContent = `当前已保存状态：${result.enabled ? "开启" : "关闭"} · 治理 revision ${result.governance_revision}`;
    return result;
  };
  const refresh = async () => {
    if (busy || !current()) return;
    setBusy(true);
    state.textContent = "正在读取权限状态...";
    try {
      const result = await readStatus();
      if (!result) return;
      if (!draftChanged) input.checked = result.enabled;
      draftChanged = input.checked !== currentEnabled;
      state.textContent = draftChanged ? "目标选择已保留，尚未保存。" : "";
    } catch (error) {
      if (current()) {
        currentEnabled = null;
        currentState.textContent = "当前权限状态不可用";
        state.textContent = "未能读取权限状态，暂不能保存：" + (error.message || String(error));
      }
    } finally {
      setBusy(false);
    }
  };
  input.onchange = () => {
    if (busy || !current()) return;
    draftChanged = input.checked !== currentEnabled;
    state.textContent = draftChanged ? "目标已选择，保存后生效。" : "";
    setBusy(false);
  };
  refreshButton.onclick = refresh;
  button.onclick = async () => {
    if (busy || !current() || currentEnabled === null || input.checked === currentEnabled) return;
    const enabled = input.checked;
    let submitted = false, acknowledged = false;
    try {
      if (!voter.value.trim() || !password.value || !reason.value.trim())
        throw new Error("请填写本套易辰根管理员的人物 ID、易辰登录密码和操作理由。");
      setBusy(true);
      submitting = true;
      state.textContent = "正在验证并保存权限状态...";
      submitted = true;
      await beichenGovernanceHostRequest("root_set_beichen_core", {
        voter_person_id: voter.value.trim(), password: password.value,
        enabled, reason: reason.value.trim(),
      });
      acknowledged = true;
      const confirmed = await readStatus();
      if (!confirmed) return;
      if (confirmed.enabled !== enabled) throw new Error("当前权限状态与提交目标不一致");
      draftChanged = false;
      confirmedVoter = voter.value; confirmedReason = reason.value;
      state.textContent = `权限已${enabled ? "开启" : "关闭"}并回读确认。`;
    } catch (error) {
      if (current()) {
        const detail = error.message || String(error);
        const rejected = !acknowledged && /governance_credential\.(authentication_failed|forbidden|credential_locked|credential_revoked|not_registered)|password_invalid|invalid_request/.test(detail);
        if (submitted && !rejected) {
          currentEnabled = null;
          currentState.textContent = "当前权限状态尚未确认";
        }
        state.textContent = (acknowledged ? "已提交，但回读未确认，目标已保留：" : rejected || !submitted ? "未保存，目标已保留：" : "保存结果尚未确认，请刷新核对，目标已保留：") + detail;
      }
    } finally {
      password.value = "";
      submitting = false;
      setBusy(false);
    }
  };
  await refresh();
}

function bindPersonaPromptDisplay(modes, isCurrent = () => true) {
  let generation = 0;
  const cache = new Map();
  const sourceInput = byId("promptSource"), modeInput = byId("promptWorkMode");
  const content = byId("personaPromptContent"), metadata = byId("promptMetadata");
  const tokenInfo = byId("promptTokenInfo");
  sourceInput.value = "configuration";
  const reset = (nextModes) => {
    generation++;
    cache.clear();
    const selected = Number(modeInput.value);
    modeInput.innerHTML = nextModes.map((item) =>
      `<option value="${escapeHtml(item.mode_id)}">${escapeHtml(item.mode_id)} · ${escapeHtml(item.title)}</option>`,
    ).join("");
    modeInput.value = String(nextModes.some((item) => Number(item.mode_id) === selected)
      ? selected : (nextModes[0]?.mode_id || 1));
  };
  const refresh = async (force = false) => {
    const current = ++generation;
    const source = sourceInput.value;
    const workModeId = Number(modeInput.value);
    metadata.textContent = "正在读取...";
    const request = {
      section: "personality",
      source,
      work_mode_id: workModeId,
    };
    let value;
    try {
      const desktopHostAvailable = embedded && window.parent !== window;
      if (!desktopHostAvailable && source !== "configuration")
        throw new Error("请在已登录的易辰桌面查看上次实际发送的内容");
      const key = JSON.stringify(request);
      if (force) cache.delete(key);
      if (!cache.has(key)) cache.set(key, desktopHostAvailable
        ? beichenSettingsHostRequest("prompt_read", request)
        : api(
            "/api/hub/prompts?section=personality&source=configuration&work_mode_id=" +
              encodeURIComponent(workModeId),
          ));
      const pending = cache.get(key);
      try {
        value = await pending;
      } catch (error) {
        if (cache.get(key) === pending) cache.delete(key);
        throw error;
      }
    } catch (error) {
      if (current === generation && isCurrent() && content.isConnected) {
        metadata.textContent = error.message || String(error);
        content.value = "";
        tokenInfo.innerHTML = "";
      }
      return;
    }
    if (current !== generation || !isCurrent() || !content.isConnected) return;
    content.value = String(value.content || "");
    metadata.textContent =
      value.state === "available"
        ? `${value.source === "latest" ? "上次实际发送的内容" : "按当前设置预览"} · ${value.created_at || "未记录"}${value.snapshot_id ? " · " + value.snapshot_id : ""}`
        : `不可用 · ${value.reason_code || "未提供原因"}`;
    tokenInfo.innerHTML =
      `<div class="summaryItem"><span>脚本预估</span><strong>${escapeHtml(value.token_estimate ?? 0)}</strong></div>
      <div class="summaryItem"><span>估算口径</span><strong>${escapeHtml(value.token_estimate_kind || "未报告")}</strong></div>
      <div class="summaryItem"><span>包含工具 Schema</span><strong>${value.includes_tool_schemas ? "是" : "否"}</strong></div>`;
  };
  sourceInput.onchange = () => refresh();
  modeInput.onchange = () => refresh();
  byId("refreshPersonaPrompt").onclick = () => refresh(true);
  reset(modes);
  return { refresh, reset };
}

async function loadPersonaV3() {
  if (v3View === "persona-memes") return loadMemeLibraryV3();
  if (v3View === "persona-runtime") {
    await loadModule01RuntimeSettings(app);
    return;
  }
  return loadHub(app);
}
