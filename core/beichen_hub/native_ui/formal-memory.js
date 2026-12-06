const FORMAL_MEMORY_PAGE_SIZES = [1, 5, 10, 20, 50];
const FORMAL_MEMORY_VIEWS = {
  dialogue: { label: "对话记忆", dataset: "formal_memory_dialogue" },
  all: { label: "全量记忆", dataset: "formal_memory" },
};

function formalMemoryFailure(error, stage) {
  const code = String(error?.message || error);
  if (code.includes("maintenance_conflict"))
    return "此条目已被其他操作修改，本次修改未保存。请核对最新版本；当前草稿仍保留。";
  if (code.includes("maintenance_reauth_failed"))
    return "本次维护未通过治理授权、身份复验或保存校验；当前草稿仍保留。";
  if (code.includes("maintenance_not_found"))
    return "未找到此正式记忆条目；当前草稿仍保留。";
  return stage + "失败：" + (/^[a-zA-Z0-9_.:-]+$/.test(code) ? code : "未取得有效响应") + "。当前输入仍保留。";
}

function validateFormalMemoryDraft(scope, original) {
  const zones = BeichenTableFields.readMemoryZonesEditor(scope, original);
  const fields = [[scope.querySelector("[data-x-memory-type]"), "记忆类型", zones.memory_type]];
  for (const input of scope.querySelectorAll("[data-x-memory-path]")) {
    const labels = { ingress_domain: "入口域", stable_endpoint: "稳定端点", activity_scope: "活动范围" };
    fields.push([input, labels[input.dataset.xMemoryPath], zones.path[input.dataset.xMemoryPath]]);
  }
  for (const [input, label, value] of fields) {
    input.removeAttribute("aria-invalid");
    if (!value || new TextEncoder().encode(value).length > 1024) {
      input.setAttribute("aria-invalid", "true");
      input.focus();
      throw new Error(label + "不能为空，且 UTF-8 内容不能超过 1024 字节。");
    }
  }
  if (zones.memory_type.split(".").length !== 2 || zones.memory_type.split(".").some((part) => !part)) {
    fields[0][0].setAttribute("aria-invalid", "true");
    fields[0][0].focus();
    throw new Error("记忆类型必须由两个非空部分组成，以一个英文句点分隔。");
  }
  return zones;
}

async function loadFormalMemoryTable() {
  const pages = { dialogue: { page: 1, pageSize: DEFAULT_PAGE_SIZE }, all: { page: 1, pageSize: DEFAULT_PAGE_SIZE } };
  let view = "dialogue", current = null, detail = null, dirty = false, pageNotice = "", generation = 0;
  const read = async (nextView = view, nextPage = pages[nextView]) => {
    if (detail) throw new Error("请先关闭记忆详情，当前输入仍保留。");
    const request = ++generation, scope = xingshiTableScopeKey();
    const candidatePage = { ...nextPage, pageSize: FORMAL_MEMORY_PAGE_SIZES.includes(nextPage.pageSize) ? nextPage.pageSize : DEFAULT_PAGE_SIZE };
    let pageResult;
    try { pageResult = await queryXingshiPageAdaptive(FORMAL_MEMORY_VIEWS[nextView].dataset, candidatePage); }
    catch (error) {
      if (request !== generation || detail || scope !== xingshiTableScopeKey()) return;
      throw error;
    }
    if (request !== generation || detail || scope !== xingshiTableScopeKey()) return;
    view = nextView;
    pages[view] = candidatePage;
    current = pageResult.result;
    pageNotice = pageResult.adjustmentNotice;
    render();
  };
  const reportRead = async (nextView = view, nextPage = pages[nextView]) => {
    try { await read(nextView, nextPage); }
    catch (error) {
      const state = byId("formalMemoryPageState");
      if (state) state.textContent = formalMemoryFailure(error, "读取" + FORMAL_MEMORY_VIEWS[nextView].label);
    }
  };
  const render = () => {
    app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
      <div class="formalMemoryTabs" role="tablist" aria-label="正式记忆视图">${Object.entries(FORMAL_MEMORY_VIEWS).map(([key, item]) => `<button type="button" role="tab" data-memory-view="${key}" aria-selected="${key === view}">${item.label}</button>`).join("")}</div>
      <section class="settings-group"><div class="settings-group-body"><div class="settings-table-scroll"><table class="v3Table formalMemoryTable"><thead><tr><th>渠道</th><th>对话者 / 来源</th><th>内容</th><th>类型 / 状态</th><th>修改时间</th><th></th></tr></thead><tbody>${current.records.map((record, index) => `<tr><td>${escapeHtml(record.source_channel || "未记录渠道")}<div class="mini">${escapeHtml(record.source_activity_scope || "")}</div></td><td>${escapeHtml(record.sender_label || "未记录来源身份")}</td><td><div class="formalMemoryPreview">${escapeHtml(record.content_preview || "本条目未提供文本预览")}</div><small class="mini">${escapeHtml(record.canonical_memory_id || record.record_id || "")}</small></td><td>${escapeHtml(record.memory_type || record.memory_kind || "未记录类型")}<div class="mini">${escapeHtml(record.memory_status || "未记录状态")}</div></td><td>${escapeHtml(record.modified_at || (record.updated_at_unix_ms ? new Date(record.updated_at_unix_ms).toLocaleString() : "未记录"))}</td><td><button type="button" data-memory-index="${index}">查看</button></td></tr>`).join("") || '<tr><td colspan="6" class="muted">暂无记录</td></tr>'}</tbody></table></div><div id="formalMemoryPager"></div><div id="formalMemoryPageState" class="status" role="status">${escapeHtml(pageNotice)}</div></div></section></div>`;
    app.querySelectorAll("[data-memory-index]").forEach((button) => {
      const record = current.records[Number(button.dataset.memoryIndex)];
      const preview = button.closest("tr").querySelector(".formalMemoryPreview");
      if (record.content_preview_truncated) {
        preview.dataset.truncated = "true";
        preview.title = "预览已截断，完整记录见详情";
      }
      button.onclick = () => openMemory(record);
    });
    app.querySelectorAll("[data-memory-view]").forEach((button) => {
      button.onclick = () => reportRead(button.dataset.memoryView);
    });
    renderPager(byId("formalMemoryPager"), pages[view], current.total,
      (next) => read(view, next), { label: FORMAL_MEMORY_VIEWS[view].label, pageSizeOptions: FORMAL_MEMORY_PAGE_SIZES });
    createRefreshController({ refresh: () => read(), hasDraft: () => dirty || Boolean(detail) }).bind(app);
    mountV3PageFrame();
    if (typeof xingshiExternalAccess !== "undefined") xingshiExternalAccess.bindView(() => dirty || detail ? undefined : reportRead());
  };
  const openMemory = async (record) => {
    if (detail) return;
    const id = record.canonical_memory_id || record.record_id;
    const displayScope = xingshiTableScopeKey();
    const dialog = document.createElement("dialog");
    dialog.className = "xModal formalMemoryDialog settings-dialog";
    dialog.setAttribute("aria-labelledby", "formalMemoryDetailTitle");
    dialog.innerHTML = `<header class="formalMemoryDialogHeader"><div><h3 id="formalMemoryDetailTitle">记忆详情</h3><small>${escapeHtml(id)}</small></div><button type="button" class="secondary" data-memory-close title="关闭详情" aria-label="关闭详情">关闭</button></header>
      <div class="formalMemoryDialogBody"><div data-memory-metadata class="muted"></div><div data-memory-zones></div>
      <details><summary>完整记录</summary><pre data-memory-raw></pre></details>
      <section data-memory-review-panel hidden><h4>最新记录（当前草稿尚未保存）</h4><pre data-memory-latest></pre><button type="button" data-memory-accept-version class="secondary">已核对，保留修改并采用最新版本</button></section></div>
      <footer class="formalMemoryDialogFooter"><div class="settings-actions"><button type="button" data-memory-update disabled>保存修改</button><button type="button" data-memory-tombstone class="danger" disabled>作废条目</button><button type="button" data-memory-reload class="secondary">重新读取详情</button><button type="button" data-memory-discard class="secondary" hidden>放弃修改并关闭</button></div><div data-memory-state class="status" role="status">正在读取详情...</div></footer>`;
    document.body.append(dialog);
    detail = dialog;
    dialog.showModal();
    const get = (name) => dialog.querySelector(`[data-memory-${name}]`);
    const state = get("state"), scope = get("zones");
    let target = null, latest = null, saving = false, loading = false, uncertain = false, needsRefresh = false, lastReason = "", lastActorPersonId = "";
    const unregisterLeave = typeof registerSettingsHostLeaveGuard === "function"
      ? registerSettingsHostLeaveGuard(() => saving ? { kind: "block", message: "正在提交并核对记忆修改。" }
        : dirty || uncertain ? { kind: "confirm", message: "记忆详情仍有未保存或待核对的修改。" } : null)
      : () => {};
    const toggle = () => {
      get("update").disabled = get("tombstone").disabled = !target || saving || loading || uncertain;
      get("reload").disabled = saving || loading;
      get("close").disabled = saving;
      get("discard").disabled = saving;
      get("accept-version").disabled = saving || loading;
      scope.querySelectorAll("input:not([readonly]),textarea:not([readonly]),select").forEach((input) => {
        input.disabled = saving || loading;
      });
    };
    const showTarget = (value) => {
      scope.innerHTML = BeichenTableFields.renderMemoryZonesEditor(value.zones);
      get("metadata").textContent = "创建时间：" + value.created_at + " · 修改时间：" + value.modified_at;
      get("raw").textContent = JSON.stringify(value, null, 2);
    };
    const validTarget = (value) => {
      if (!value || value.canonical_memory_id !== id || value.zones?.canonical_memory_id !== id || !value.modified_at)
        throw new Error("xingshi.formal_memory_detail_response_invalid");
      return value;
    };
    dialog.addEventListener("input", (event) => {
      if (event.target.matches("input:not([readonly]),textarea:not([readonly])")) dirty = true;
    });
    const close = async (discard = false) => {
      if (saving) return;
      if (dirty && !discard) {
        state.textContent = "当前修改尚未保存。可继续编辑，或明确放弃修改后关闭。";
        get("discard").hidden = false;
        return;
      }
      dialog.close();
      dialog.remove();
      unregisterLeave();
      detail = null;
      dirty = false;
      if (needsRefresh) await reportRead();
    };
    get("close").onclick = () => close();
    get("discard").onclick = () => close(true);
    dialog.oncancel = (event) => { event.preventDefault(); void close(); };
    const loadTarget = async () => {
      if (loading || saving) return;
      loading = true;
      toggle();
      state.textContent = target ? "正在读取最新版本，当前草稿保持不变..." : "正在读取详情...";
      get("reload").disabled = true;
      latest = null;
      get("review-panel").hidden = true;
      try {
        xingshiAssertTableScope(displayScope);
        const result = validTarget(await xingshiFormalHostRequest("memory_maintenance_target", { canonical_memory_id: id }));
        xingshiAssertTableScope(displayScope);
        if (!dialog.isConnected) return;
        if (!target) {
          target = result;
          showTarget(target);
          state.textContent = "";
        } else {
          latest = result;
          get("latest").textContent = JSON.stringify(result, null, 2);
          get("review-panel").hidden = false;
          state.textContent = "已读取最新记录，尚未覆盖草稿或更改保存版本。";
        }
        get("reload").textContent = "核对最新版本";
      } catch (error) {
        state.textContent = formalMemoryFailure(error, "读取记忆详情");
      } finally { loading = false; toggle(); }
    };
    get("reload").onclick = loadTarget;
    get("accept-version").onclick = () => {
      if (!latest || saving) return;
      const draft = BeichenTableFields.readMemoryZonesEditor(scope, target.zones);
      target = latest;
      showTarget(target);
      scope.querySelector("[data-x-memory-type]").value = draft.memory_type;
      scope.querySelectorAll("[data-x-memory-path]").forEach((input) => { input.value = draft.path[input.dataset.xMemoryPath]; });
      latest = null;
      uncertain = false;
      dirty = true;
      get("review-panel").hidden = true;
      state.textContent = "已采用核对后的版本，保留类型和路径修改；尚未保存，请重新验证。";
      toggle();
    };
    const submit = async (action) => {
      if (!target || saving || loading || uncertain) return;
      let stage = "校验字段", attempted = false, password = "";
      try {
        xingshiAssertTableScope(displayScope);
        const zones = action === "update" ? validateFormalMemoryDraft(scope, target.zones) : null;
        saving = true;
        toggle();
        stage = "身份验证";
        const authorization = await requestProtectedSave(action === "update" ? "保存正式记忆修改" : "确认作废条目", {
          initialReason: lastReason,
          includeActor: true,
          confirmLabel: action === "update" ? "确认保存" : "确认作废",
          warning: action === "tombstone" ? "将正文替换为作废说明、清空关系并标记为受损；记录仍保留，不是物理删除。当前未保存修改不会一起提交。" : "",
        });
        lastReason = authorization.reason;
        lastActorPersonId = authorization.actorPersonId;
        password = authorization.password;
        xingshiAssertTableScope(displayScope);
        stage = action === "update" ? "提交修改" : "提交作废";
        state.textContent = "正在" + stage + "...";
        attempted = true;
        const result = await xingshiFormalHostRequest("memory_maintain", {
          actor_person_id: lastActorPersonId, password, canonical_memory_id: id,
          expected_modified_at: target.modified_at, action, zones, reason: lastReason,
        });
        xingshiAssertTableScope(displayScope);
        stage = "核对提交结果";
        const saved = validTarget(result?.target);
        if (saved.modified_at === target.modified_at) throw new Error("xingshi.formal_memory_revision_not_advanced");
        if (action === "update" && (saved.zones.memory_type !== zones.memory_type ||
            Object.keys(zones.path).some((key) => saved.zones.path?.[key] !== zones.path[key])))
          throw new Error("xingshi.formal_memory_edited_fields_mismatch");
        if (action === "tombstone" && (saved.zones.memory_status?.state !== "damaged" ||
            saved.zones.body_parts?.[0]?.kind !== "human_maintenance_tombstone"))
          throw new Error("xingshi.formal_memory_tombstone_mismatch");
        target = saved;
        if (action === "tombstone") showTarget(target);
        else {
          get("metadata").textContent = "创建时间：" + target.created_at + " · 修改时间：" + target.modified_at;
          get("raw").textContent = JSON.stringify(target, null, 2);
        }
        dirty = false;
        needsRefresh = true;
        get("discard").hidden = true;
        state.textContent = action === "update" ? "修改已保存并回读确认。" : "条目已作废并回读确认，记录未物理删除。";
      } catch (error) {
        if (error.message === "save_cancelled") { state.textContent = "已取消验证，当前修改仍保留。"; return; }
        const code = String(error.message || error);
        const rejected = /maintenance_conflict|maintenance_reauth_failed|maintenance_not_found/.test(code);
        uncertain = attempted && !rejected;
        const safeError = new Error(password ? code.replaceAll(password, "[redacted]") : code);
        state.textContent = stage === "校验字段" ? code :
          (uncertain ? "提交结果尚未确认，请先核对最新版本，不会自动重复写入。" : "") + formalMemoryFailure(safeError, stage);
      } finally {
        password = "";
        saving = false;
        toggle();
      }
    };
    get("update").onclick = () => submit("update");
    get("tombstone").onclick = () => submit("tombstone");
    await loadTarget();
  };
  await read();
}
