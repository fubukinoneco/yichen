// Modal projections reuse formal-tables' exact-read and protected-mutation contracts.
async function chooseXingshiRecords(dataset, initial = [], multiple = true, scope = xingshiTableScopeKey()) {
  xingshiAssertTableScope(scope);
  return new Promise((resolve) => {
    const dialog = document.createElement("dialog"), page = { page: 1, pageSize: DEFAULT_PAGE_SIZE }, chosen = new Map(initial.map((id) => [id, { record_id: id }]));
    let query = "", generation = 0, closed = false;
    dialog.className = "xModal xingshiRecordDialog xingshiRecordPicker settings-dialog";
    dialog.setAttribute("aria-label", dataset === "formal_memory" ? "选择来源记忆" : "选择人物记录");
    dialog.innerHTML = `<header class="xingshiRecordDialogHeader"><h3>${dataset === "formal_memory" ? "选择来源记忆" : "选择人物"}</h3><button type="button" data-picker-cancel class="secondary">取消</button></header><div class="xingshiRecordDialogBody"><label class="settings-field"><span>检索</span><input type="search" data-picker-query></label><div data-picker-rows></div><div data-picker-pager></div></div><footer class="xingshiRecordDialogFooter"><span data-picker-count></span><button type="button" data-picker-use>采用选择</button><div data-picker-state class="status" role="status"></div></footer>`;
    document.body.append(dialog); dialog.showModal();
    const get = (name) => dialog.querySelector(`[data-picker-${name}]`);
    const unregisterPickerLeave = typeof registerSettingsHostLeaveGuard === "function"
      ? registerSettingsHostLeaveGuard(() => (chosen.size !== initial.length || initial.some(id => !chosen.has(id)))
        ? { kind: "confirm", message: "仍有尚未采用的记录选择。" } : null)
      : () => {};
    const count = () => { get("count").textContent = `已选择 ${chosen.size} 项`; get("use").disabled = chosen.size === 0; };
    const close = (value) => { if (closed) return; closed = true; unregisterPickerLeave(); dialog.close(); dialog.remove(); resolve(value); };
    get("cancel").onclick = () => close(null);
    dialog.oncancel = (event) => { event.preventDefault(); close(null); };
    get("use").onclick = () => { try { xingshiAssertTableScope(scope); if (!xingshiTableDataAvailable()) throw new Error(xingshiExternalAccess.reason()); close([...chosen.values()]); } catch (error) { get("state").textContent = error.message; } };
    const read = async () => {
      const request = ++generation; get("state").textContent = "正在读取...";
      try {
        xingshiAssertTableScope(scope);
        const { result } = await queryXingshiPageAdaptive(dataset, page, query || null);
        xingshiAssertTableScope(scope); if (closed || request !== generation) return;
        get("rows").innerHTML = result.records.map((record, index) => {
          const id = dataset === "formal_memory" ? record.canonical_memory_id || record.record_id : record.record_id;
          if (!id) return "";
          return `<label class="xingshiPickerRow"><input type="${multiple ? "checkbox" : "radio"}" name="xingshi-picker" data-picker-index="${index}" ${chosen.has(id) ? "checked" : ""}><span><strong>${escapeHtml(dataset === "formal_memory" ? record.content_preview || record.sender_label || id : xingshiSummaryValue(record, "person_label"))}</strong><small>${escapeHtml(record.person_id || id)}</small></span></label>`;
        }).join("") || '<p class="muted">没有匹配记录。</p>';
        get("rows").querySelectorAll("[data-picker-index]").forEach((input) => { input.onchange = () => {
          const record = result.records[Number(input.dataset.pickerIndex)], id = dataset === "formal_memory" ? record.canonical_memory_id || record.record_id : record.record_id;
          if (!multiple) chosen.clear();
          if (input.checked) chosen.set(id, { ...record, record_id: id }); else chosen.delete(id);
          if (chosen.size > 128) { chosen.delete(id); input.checked = false; get("state").textContent = "最多选择 128 项来源记忆。"; }
          count();
        }; });
        renderPager(get("pager"), page, result.total, (next) => { Object.assign(page, next); return read(); }, { label: "记录" });
        get("state").textContent = ""; count();
      } catch (error) { if (!closed) get("state").textContent = "读取失败：" + error.message; }
    };
    get("query").onchange = (event) => { query = event.target.value.trim(); page.page = 1; void read(); };
    count(); void read();
  });
}

async function openXingshiRecordDialog({ dataset, definition, preview = null, create = false, onChanged, onClosed }) {
  const dialog = document.createElement("dialog"), scope = xingshiTableScopeKey(), abortController = new AbortController();
  let target = null, editing = create, dirty = false, busy = false, changed = false, frozen = false, sourceRefs = [], memberPage = { page: 1, pageSize: 10 };
  const unregisterLeave = typeof registerSettingsHostLeaveGuard === "function"
    ? registerSettingsHostLeaveGuard(() => busy ? { kind: "block", message: "正在提交并核对记录修改。" }
      : dirty || frozen ? { kind: "confirm", message: "记录详情仍有未保存或待核对的修改。" } : null)
    : () => {};
  dialog.className = "xModal xingshiRecordDialog settings-dialog";
  dialog.setAttribute("aria-label", create ? "新增" + definition.title : definition.title + "详情");
  dialog.innerHTML = `<header class="xingshiRecordDialogHeader"><div><h3>${escapeHtml(create ? "新增" + definition.title : definition.title + "详情")}</h3><small data-record-identity></small></div><button type="button" data-detail-close class="secondary">关闭</button></header><div class="xingshiRecordDialogBody" data-detail-body></div><footer class="xingshiRecordDialogFooter"><div class="settings-actions"><button type="button" data-detail-edit class="secondary">编辑</button><button type="button" data-detail-save>保存修改</button><button type="button" data-detail-remove class="danger">${definition.deleteAction === "retire" ? "退役认知" : "删除记录"}</button><button type="button" data-detail-discard class="secondary" hidden>放弃修改并关闭</button></div><div data-detail-state class="status" role="status">正在读取完整记录...</div></footer>`;
  document.body.append(dialog); dialog.showModal();
  const get = (name) => dialog.querySelector(`[data-detail-${name}]`), state = get("state"), body = get("body");
  const toggle = () => {
    const blocked = !xingshiTableDataAvailable();
    get("edit").hidden = editing || create || definition.readonly;
    get("edit").disabled = busy || frozen || blocked || !xingshiActionAllowed(target?.mutation_capabilities, "update");
    get("save").hidden = !editing; get("save").disabled = busy || frozen || blocked || !target;
    get("remove").hidden = create || !definition.deleteAction || definition.readonly || isXingshiBeichenSelf(target?.record);
    get("remove").disabled = busy || frozen || blocked || !xingshiActionAllowed(target?.mutation_capabilities, definition.deleteAction);
    get("close").disabled = busy; get("discard").disabled = busy;
    body.querySelectorAll("input:not([readonly]),textarea:not([readonly]),select,button").forEach((input) => {
      input.disabled = busy || frozen || blocked || Boolean(input.dataset.domainAction && !xingshiActionAllowed(target?.mutation_capabilities, input.dataset.domainAction));
    });
  };
  window.addEventListener("xingshi-external-access", toggle);
  const close = async (discard = false) => {
    if (busy) return;
    if (dirty && !discard) { state.textContent = "当前修改未保存。"; get("discard").hidden = false; return; }
    window.removeEventListener("xingshi-external-access", toggle);
    unregisterLeave(); abortController.abort(); dialog.close(); dialog.remove(); onClosed(); if (changed || frozen) await onChanged();
  };
  get("close").onclick = () => close(); get("discard").onclick = () => close(true);
  dialog.oncancel = (event) => { event.preventDefault(); void close(); };
  dialog.addEventListener("input", (event) => { if (editing && !event.target.readOnly) dirty = true; });
  const renderMembers = () => {
    const members = target.record.memberships;
    if (dataset !== "social_organizations" || !Array.isArray(members) || editing) return;
    const host = body.querySelector("[data-organization-members]");
    const start = (memberPage.page - 1) * memberPage.pageSize, rows = members.slice(start, start + memberPage.pageSize);
    host.innerHTML = `<header><h4>成员关联（${members.length}）</h4><button type="button" data-member-add data-domain-action="membership_attach" class="secondary">添加关联</button></header><div class="settings-table-scroll"><table class="v3Table"><thead><tr><th>人物</th><th>关系</th><th>备注</th><th></th></tr></thead><tbody>${rows.map((member, index) => `<tr><td><span data-member-label="${escapeHtml(member.person_record_id)}">人物记录 ${escapeHtml(member.person_record_id)}</span></td><td>${escapeHtml(member.relation_label || "")}</td><td><div class="xingshiRecordPreview">${escapeHtml(member.notes || "")}</div></td><td><button type="button" class="secondary" data-member-edit="${start + index}">查看关联</button></td></tr>`).join("") || '<tr><td colspan="4">没有成员关联。</td></tr>'}</tbody></table></div><div data-member-pager></div>`;
    const add = host.querySelector("[data-member-add]"); add.disabled = !xingshiActionAllowed(target.mutation_capabilities, "membership_attach") || frozen;
    add.onclick = () => openMember(null);
    host.querySelectorAll("[data-member-edit]").forEach((button) => { button.onclick = () => openMember(members[Number(button.dataset.memberEdit)]); });
    renderPager(host.querySelector("[data-member-pager]"), memberPage, members.length, (next) => { Object.assign(memberPage, next); renderMembers(); }, { label: "关联" });
    void (async () => {
      try {
        const { result } = await queryXingshiPageAdaptive("social_organization_memberships", { ...memberPage }, null, target.record_id);
        xingshiAssertTableScope(scope); if (!dialog.isConnected || editing) return;
        for (const member of result.records) {
          const label = [...host.querySelectorAll("[data-member-label]")].find((node) => node.dataset.memberLabel === member.person_record_id);
          if (label) label.textContent = [xingshiPreviewText(xingshiSummaryValue(member, "person_label")), member.person_id].filter(Boolean).join(" · ");
        }
      } catch (error) { if (dialog.isConnected) state.textContent = "成员显示名暂未回读，关联记录仍按原标识显示：" + error.message; }
    })();
  };
  const render = () => {
    const record = target.record;
    dialog.querySelector("[data-record-identity]").textContent = create ? "保存后由宿主生成标识" : target.record_id + (target.modified_at ? " · " + target.modified_at : "");
    body.innerHTML = editing ? `<fieldset class="xingshiBusinessEditor">${renderXingshiBusinessEditor(dataset, definition, record)}</fieldset>${create ? '<section class="xingshiDetailGroup"><h4>来源记忆</h4><button type="button" data-pick-source class="secondary">选择来源记忆</button><div data-picked-source></div></section>' : `<section class="xingshiDetailGroup"><h4>来源记忆（保留原值）</h4>${BeichenTableFields.renderReadonly(sourceRefs)}</section>`}`
      : renderXingshiRecordGroups(dataset, definition, record) + (dataset === "social_organizations" ? '<section class="xingshiDetailGroup" data-organization-members></section>' : "") + `<details class="xingshiRawRecord"><summary>完整记录与操作能力</summary><pre>${escapeHtml(JSON.stringify({ record, mutation_capabilities: target.mutation_capabilities }, null, 2))}</pre></details>`;
    if (editing) BeichenTableFields.bind(body);
    const pick = body.querySelector("[data-pick-source]");
    if (pick) pick.onclick = async () => {
      try {
        const selected = await chooseXingshiRecords("formal_memory", sourceRefs, true, scope);
        if (selected && dialog.isConnected) { sourceRefs = selected.map((item) => item.record_id); dirty = true; body.querySelector("[data-picked-source]").textContent = sourceRefs.join("\n"); }
      } catch (error) { state.textContent = error.message; }
    };
    if (!editing) renderMembers();
    if (!create && !definition.readonly && !xingshiActionAllowed(target.mutation_capabilities, "update")) state.textContent = xingshiActionDenial(target.mutation_capabilities, "update");
    get("remove").title = xingshiActionAllowed(target.mutation_capabilities, definition.deleteAction) ? "" : xingshiActionDenial(target.mutation_capabilities, definition.deleteAction);
    toggle();
  };
  const apply = async (action, payload, refs) => {
    if (busy || frozen) return;
    busy = true; toggle(); state.textContent = "正在逐次验证候选...";
    try {
      const saved = await runXingshiPreservingSave({ savedRow: dialog, captureOtherDrafts: () => [],
        commit: () => submitXingshiBusinessMutation({ dataset, definition, target: create ? null : target, action, payload, sourceRefs: refs, signal: abortController.signal, displayScope: scope }),
        refreshAndRestore: async () => {} });
      changed ||= !saved.unchanged; dirty = false; editing = false;
      if (!saved.target) { busy = false; await close(); return; }
      target = saved.target; sourceRefs = xingshiSourceRefs(target.record); create = false;
      state.textContent = saved.unchanged ? "未修改记录，已回读确认。" : "已保存并精确回读确认。"; render();
    } catch (error) {
      frozen = Boolean(error.unconfirmed);
      state.textContent = error.message === "save_cancelled" ? "已取消验证，草稿仍保留。" :
        (frozen ? (error.receiptConfirmed ? "已取得执行回执，但回读未确认。" : "提交结果未确认。") + " 本候选不会重复发送。候选编号：" + error.mutationId + "。" : "未保存：") + error.message;
    } finally { busy = false; toggle(); }
  };
  const openMember = async (member) => {
    if (busy || frozen) return;
    const child = document.createElement("dialog"); child.className = "xModal xingshiRecordDialog xingshiMemberDialog settings-dialog";
    child.setAttribute("aria-label", member ? "成员关联详情" : "添加成员关联");
    let personRecordId = member?.person_record_id || "", refs = member ? xingshiSourceRefs(member) : [], childBusy = false, childDirty = false;
    const unregisterMemberLeave = typeof registerSettingsHostLeaveGuard === "function"
      ? registerSettingsHostLeaveGuard(() => childBusy ? { kind: "block", message: "正在提交并核对成员关联。" }
        : childDirty ? { kind: "confirm", message: "成员关联仍有未保存的修改。" } : null)
      : () => {};
    child.innerHTML = `<header class="xingshiRecordDialogHeader"><h3>${member ? "成员关联详情" : "添加成员关联"}</h3><button type="button" data-member-close class="secondary">关闭</button></header><div class="xingshiRecordDialogBody"><section class="xingshiDetailGroup"><h4>关联目标</h4><output data-member-person>${escapeHtml(personRecordId || "未选择人物")}</output>${member ? "" : '<button type="button" data-member-pick class="secondary">选择人物</button>'}</section><label class="settings-field"><span>关系标签</span><input data-member-relation value="${escapeHtml(member?.relation_label || "")}"></label><label class="settings-field"><span>关联备注</span><textarea data-member-notes>${escapeHtml(member?.notes || "")}</textarea></label><section class="xingshiDetailGroup"><h4>来源记忆</h4>${member ? BeichenTableFields.renderReadonly(refs) : '<button type="button" data-member-sources class="secondary">选择来源记忆</button><output data-member-source-list></output>'}</section>${member ? `<details><summary>原始关联与审计</summary><pre>${escapeHtml(JSON.stringify(member, null, 2))}</pre></details>` : ""}</div><footer class="xingshiRecordDialogFooter"><div class="settings-actions"><button type="button" data-member-save>保存关联</button>${member ? '<button type="button" data-member-detach class="danger">移除关联</button>' : ""}</div><div data-member-state class="status" role="status"></div></footer>`;
    document.body.append(child); child.showModal();
    const getMember = (name) => child.querySelector(`[data-member-${name}]`);
    const discard = document.createElement("button"); discard.type = "button"; discard.className = "secondary"; discard.textContent = "放弃修改并关闭"; discard.hidden = true;
    child.querySelector(".settings-actions").append(discard);
    const closeMember = (abandon = false) => {
      if (childBusy) return;
      if (childDirty && !abandon) { getMember("state").textContent = "当前关联修改未保存。"; discard.hidden = false; return; }
      unregisterMemberLeave(); window.removeEventListener("xingshi-external-access", toggleMember); child.close(); child.remove();
    };
    discard.onclick = () => closeMember(true);
    const toggleMember = () => {
      child.querySelectorAll("button,input,textarea").forEach((input) => { input.disabled = childBusy || frozen || !xingshiTableDataAvailable(); });
      getMember("close").disabled = discard.disabled = childBusy;
      getMember("save").disabled ||= !xingshiActionAllowed(target.mutation_capabilities, member ? "membership_update" : "membership_attach");
      if (member) getMember("detach").disabled ||= !xingshiActionAllowed(target.mutation_capabilities, "membership_detach");
    };
    window.addEventListener("xingshi-external-access", toggleMember);
    child.addEventListener("input", (event) => { if (!event.target.readOnly) childDirty = true; });
    getMember("close").onclick = () => closeMember(); child.oncancel = (event) => { event.preventDefault(); closeMember(); };
    if (!member) {
      getMember("pick").onclick = async () => { try { const picked = await chooseXingshiRecords("relationship_records", [], false, scope); if (picked && child.isConnected) { personRecordId = picked[0].record_id; childDirty = true; getMember("person").textContent = picked[0].person_id + " · " + xingshiPreviewText(xingshiSummaryValue(picked[0], "person_label")); } } catch (error) { getMember("state").textContent = error.message; } };
      getMember("sources").onclick = async () => { try { const picked = await chooseXingshiRecords("formal_memory", refs, true, scope); if (picked && child.isConnected) { refs = picked.map((record) => record.record_id); childDirty = true; getMember("source-list").textContent = refs.join("\n"); } } catch (error) { getMember("state").textContent = error.message; } };
    }
    const sendMember = async (action) => {
      if (childBusy || !xingshiActionAllowed(target.mutation_capabilities, action)) return;
      const payload = { person_record_id: personRecordId };
      if (action !== "membership_detach") {
        for (const [key, control] of [["relation_label", "relation"], ["notes", "notes"]]) {
          const value = getMember(control).value;
          if (member && value === (member[key] || "")) continue;
          if (member && !value.trim() && member[key]) { getMember("state").textContent = "现有关联合同不支持清空此字段：" + (key === "notes" ? "关联备注" : "关系标签") + "。本次未提交。"; return; }
          payload[key] = value.trim() ? value : null;
        }
        if (member && Object.keys(payload).length === 1) { getMember("state").textContent = "没有可保存的关联修改。"; return; }
        if (!member && !payload.relation_label) { getMember("state").textContent = "关系标签不能为空。"; return; }
      }
      if (!personRecordId) { getMember("state").textContent = "请选择真实人物记录。"; return; }
      childBusy = true; child.querySelectorAll("button,input,textarea").forEach((input) => { input.disabled = true; });
      try {
        const saved = await submitXingshiBusinessMutation({ dataset, definition, target, action, payload, sourceRefs: refs, signal: abortController.signal });
        target = saved.target; changed ||= !saved.unchanged; childDirty = false; childBusy = false; closeMember(); render();
        state.textContent = saved.unchanged ? "未修改成员关联，已回读确认。" : "成员关联已保存并精确回读确认。";
      } catch (error) {
        frozen = Boolean(error.unconfirmed);
        getMember("state").textContent = error.message === "save_cancelled" ? "已取消验证。" :
          (frozen ? "关联操作结果未确认，不会再次发送。候选编号：" + error.mutationId + "。" : "关联未保存：") + error.message;
      } finally {
        childBusy = false; if (child.isConnected) toggleMember();
        toggle();
      }
    };
    const action = member ? "membership_update" : "membership_attach";
    getMember("relation").readOnly = getMember("notes").readOnly = !xingshiActionAllowed(target.mutation_capabilities, action);
    getMember("save").disabled = !xingshiActionAllowed(target.mutation_capabilities, action);
    getMember("save").onclick = () => sendMember(action);
    if (member) { getMember("detach").disabled = !xingshiActionAllowed(target.mutation_capabilities, "membership_detach"); getMember("detach").onclick = () => sendMember("membership_detach"); }
    toggleMember();
  };
  get("edit").onclick = () => { if (!busy && !frozen && xingshiActionAllowed(target?.mutation_capabilities, "update")) { editing = true; render(); } };
  get("save").onclick = () => {
    if (busy || frozen || !editing) return;
    try { xingshiAssertTableScope(scope); const payload = readXingshiBusinessEditor(body, definition, target.record, create); void apply(create ? "create" : "update", payload, sourceRefs); }
    catch (error) { state.textContent = error.message; }
  };
  get("remove").onclick = () => { if (!busy && !frozen && xingshiActionAllowed(target?.mutation_capabilities, definition.deleteAction)) void apply(definition.deleteAction, null, sourceRefs); };
  try {
    if (create) target = { dataset, display_scope: scope, record_id: "", modified_at: null, record: Object.fromEntries(definition.fields.map(([key, , type]) => [key, type === "json" ? [] : ""])), mutation_capabilities: null };
    else if (definition.readonly) {
      const indexPage = { page: 1, pageSize: 100 }, { result } = await queryXingshiPageAdaptive(dataset, indexPage, preview.record_id || preview.account_value);
      const found = result.records.find((row) => xingshiRecordId(definition, row) === xingshiRecordId(definition, preview));
      if (!found) throw new Error("索引记录已变化，请刷新列表后重新查看。");
      const { mutation_capabilities, ...record } = found;
      target = { dataset, display_scope: scope, record_id: xingshiRecordId(definition, found), modified_at: found.modified_at, record, mutation_capabilities };
    } else target = await readXingshiBusinessRecordExact(dataset, xingshiRecordId(definition, preview), preview.modified_at);
    xingshiAssertTableScope(scope); sourceRefs = xingshiSourceRefs(target.record);
    frozen = xingshiUnconfirmedMutations.has(xingshiMutationKey(scope, dataset, target.record_id));
    const pending = xingshiUnconfirmedMutations.get(xingshiMutationKey(scope, dataset, target.record_id));
    state.textContent = frozen ? "此记录有尚未确认的候选 " + pending.mutationId + "，不能重新提交。" : ""; render();
  } catch (error) { body.textContent = "未能读取完整记录：" + error.message; get("edit").hidden = get("save").hidden = get("remove").hidden = true; }
}
