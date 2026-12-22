const XINGSHI_VIEW_DATASETS = {
  "xingshi-memory-formal": "formal_memory",
  "xingshi-memory-events": "event_records",
  "xingshi-cognition-long": "cognition_records",
  "xingshi-cognition-week": "weekly_journals",
  "xingshi-cognition-month": "monthly_journals",
  "xingshi-cognition-year": "yearly_journals",
  "xingshi-social-people": "relationship_records",
  "xingshi-social-relationships": "social_organizations",
  "xingshi-social-index": "relationship_account_bindings",
  "xingshi-temporary": "temporary_knowledge",
};

const XINGSHI_TABLE_DEFINITIONS = {
  event_records: {
    title: "事件库",
    id: "record_id",
    create: true,
    sourceRefs: true,
    deleteAction: "delete",
    fields: [
      ["summary", "事件内容", "text"],
      ["occurred_week", "发生周", "text"],
      ["notes", "备注", "text"],
      ["score", "评分", "number"],
    ],
  },
  cognition_records: {
    title: "长期认知",
    id: "cognition_id",
    create: true,
    sourceRefs: true,
    deleteAction: "retire",
    fields: [
      ["content", "认知内容", "text"],
      ["short_summary", "短摘要", "text"],
      ["domain", "领域", "text"],
      ["notes", "备注", "text"],
      ["score", "权重", "number"],
      ["tags", "标签", "json"],
      ["classification_basis", "分类依据", "text"],
      ["action_hint", "行动提示", "text"],
    ],
  },
  temporary_knowledge: {
    title: "临时知识",
    id: "knowledge_id",
    create: true,
    sourceRefs: true,
    deleteAction: "delete",
    fields: [
      ["content", "内容", "text"],
      ["classification_basis", "分类依据", "text"],
      ["notes", "备注", "text"],
      ["tags", "标签", "json"],
    ],
  },
  weekly_journals: {
    title: "周记",
    id: "journal_id",
    create: false,
    deleteAction: "delete",
    fields: [
      ["title", "标题", "text"],
      ["period_start", "开始日期", "text"],
      ["period_end", "结束日期", "text"],
      ["content", "正文", "text"],
    ],
  },
  monthly_journals: {
    title: "月记",
    id: "journal_id",
    create: false,
    deleteAction: "delete",
    fields: [
      ["title", "标题", "text"],
      ["period_start", "开始日期", "text"],
      ["period_end", "结束日期", "text"],
      ["content", "正文", "text"],
      ["last_month_plan_review", "上月计划回顾", "text"],
      ["new_month_plan", "本月计划", "text"],
    ],
  },
  yearly_journals: {
    title: "年记",
    id: "journal_id",
    create: false,
    deleteAction: "delete",
    fields: [
      ["title", "标题", "text"],
      ["period_start", "开始日期", "text"],
      ["period_end", "结束日期", "text"],
      ["content", "正文", "text"],
    ],
  },
  relationship_records: {
    title: "人物与渠道身份",
    id: "person_id",
    create: false,
    sourceRefs: true,
    exactEditor: true,
    fields: [
      ["objective_identity_attributes", "客观身份（姓名等）", "json"],
      ["channel_identities", "关联账号", "json"],
      ["objective_relationships", "客观关系", "json"],
      ["subjective_relationships", "主观关系", "json"],
      ["subjective_affinity", "主观亲近度", "number"],
      ["knowledge_and_experiences", "共同经历", "json"],
      ["long_term_summary", "长期摘要", "text"],
      ["temporary_notes", "临时备注", "text"],
      ["occurred_week", "发生周", "text"],
      ["person_relationships", "人物关系（区分方向）", "json"],
    ],
  },
  social_organizations: {
    title: "组织与社会关系",
    id: "organization_id",
    create: true,
    sourceRefs: true,
    deleteAction: "delete",
    fields: [
      ["organization_kind", "组织类型", "text"],
      ["title", "名称", "text"],
      ["perception", "认知", "text"],
      ["member_notes", "成员备注", "text"],
      ["acquaintance_notes", "交往备注", "text"],
      ["memo", "备忘", "text"],
      ["tags", "标签", "json"],
    ],
  },
  relationship_account_bindings: {
    title: "人物、关系与身份查询",
    id: "record_id",
    readonly: true,
    fields: [
      ["account_key", "账号键", "text"],
      ["account_value", "账号值", "text"],
      ["person_id", "人物编号（PID）", "text"],
      ["relationship_record_id", "人物记录 ID", "text"],
      ["modified_at", "更新时间", "text"],
    ],
  },
};

const XINGSHI_TABLE_LAYOUTS = {
  event_records: { columns: [["summary", "事件摘要"], ["occurred_week", "发生周"], ["score", "评分"]], groups: [["事件", ["summary", "occurred_week", "score", "notes"]]] },
  cognition_records: { columns: [["cognition_summary", "认知摘要"], ["domain", "领域"], ["score", "权重"], ["tags", "标签"]], groups: [["认知", ["content", "short_summary", "domain", "score"]], ["分类与行动", ["tags", "classification_basis", "action_hint", "notes"]]] },
  temporary_knowledge: { columns: [["content", "内容摘要"], ["tags", "标签"]], groups: [["知识", ["content", "tags", "classification_basis", "notes"]]] },
  weekly_journals: { columns: [["period", "周期"], ["title", "标题"], ["content", "正文摘要"]], groups: [["周期", ["period_start", "period_end"]], ["日记", ["title", "content"]]] },
  monthly_journals: { columns: [["period", "周期"], ["title", "标题"], ["content", "正文摘要"]], groups: [["周期", ["period_start", "period_end"]], ["月记", ["title", "content"]], ["计划", ["last_month_plan_review", "new_month_plan"]]] },
  yearly_journals: { columns: [["period", "记录周期"], ["title", "标题"], ["content", "正文摘要"]], groups: [["周期", ["period_start", "period_end"]], ["年记", ["title", "content"]]] },
  relationship_records: { columns: [["person_id", "人物编号（PID）"], ["person_label", "身份与关联账号"], ["long_term_summary", "长期摘要"]], groups: [["身份与关联账号", ["objective_identity_attributes", "channel_identities", "channel_identity_index"]], ["关系", ["objective_relationships", "subjective_relationships", "subjective_affinity", "person_relationships"]], ["经历与摘要", ["knowledge_and_experiences", "long_term_summary", "temporary_notes", "occurred_week"]]] },
  social_organizations: { columns: [["title", "名称"], ["organization_kind", "类型"], ["perception", "认知摘要"], ["member_count", "成员"]], groups: [["组织", ["title", "organization_kind", "perception", "tags"]], ["交往记录", ["member_notes", "acquaintance_notes", "memo"]]] },
  relationship_account_bindings: { columns: [["account_key", "渠道账号"], ["account_value", "账号值"], ["person_id", "人物编号（PID）"], ["relationship_record_id", "人物记录"]], groups: [["身份索引", ["account_key", "account_value", "person_id", "relationship_record_id"]]] },
};
const XINGSHI_MUTATION_LABELS = { create: "新增", update: "保存修改", delete: "删除", retire: "退役", membership_attach: "添加成员关联", membership_update: "修改成员关联", membership_detach: "移除成员关联" };
const XINGSHI_NULLABLE_FIELDS = new Set(["notes", "classification_basis", "short_summary", "domain", "action_hint", "perception", "member_notes", "acquaintance_notes", "memo", "last_month_plan_review", "new_month_plan", "tags", "score"]);
const xingshiUnconfirmedMutations = new Map();

function xingshiTableScopeKey() {
  return typeof xingshiFormalDisplayScope === "undefined" ? "" : JSON.stringify(xingshiFormalDisplayScope);
}
function xingshiAssertTableScope(scope) {
  if (xingshiTableScopeKey() !== scope) throw new Error("身份或来源已变化，当前候选不能继续提交。");
}
function xingshiTableDataAvailable() {
  return typeof xingshiExternalAccess === "undefined" || xingshiExternalAccess.available();
}
function xingshiCapabilities(value) {
  if (value?.schema_version !== 1 || !Array.isArray(value.allowed_actions) ||
      !value.denied_actions || typeof value.denied_actions !== "object" || Array.isArray(value.denied_actions) ||
      value.allowed_actions.some((action) => typeof action !== "string" || !action || action.length > 64) ||
      new Set(value.allowed_actions).size !== value.allowed_actions.length ||
      Object.values(value.denied_actions).some((reason) => typeof reason !== "string" || !reason)) return null;
  return { schema_version: 1, allowed_actions: [...value.allowed_actions].sort(),
    denied_actions: Object.fromEntries(Object.entries(value.denied_actions).sort(([a], [b]) => a.localeCompare(b))) };
}
function xingshiActionAllowed(capabilities, action) {
  const value = xingshiCapabilities(capabilities);
  return Boolean(value && value.allowed_actions.includes(action) && !Object.hasOwn(value.denied_actions, action));
}
function xingshiActionDenial(capabilities, action) {
  const value = xingshiCapabilities(capabilities), code = value?.denied_actions[action];
  const messages = {
    "xingshi.business.organization_has_members": "组织仍有成员关联，不能删除。",
    "xingshi.business.organization_dependencies_unavailable": "尚未确认组织成员依赖，不能删除。",
    "xingshi.business.restore_error_requires_recovery": "此记录存在恢复错误，需要先沿恢复流程处理。",
  };
  return code ? messages[code] || code : "未取得此记录的可用操作能力。";
}
function xingshiDefinitiveMutationRejection(error) {
  return new Set(["xingshi.formal.business_save_reauth_failed", "xingshi.formal.business_save_invalid",
    "xingshi.formal.business_save_conflict", "xingshi.formal.business_save_not_found", "xingshi.formal.business_save_not_permitted",
    "xingshi.business.organization_has_members", "xingshi.business.organization_dependencies_unavailable",
    "xingshi.business.restore_error_requires_recovery"])
    .has(String(error?.code || error?.message || error));
}
function xingshiMutationKey(scope, dataset, recordId) { return JSON.stringify([scope, dataset, recordId]); }
function xingshiRecordId(definition, record) { return String(record.record_id || record[definition.id] || ""); }
function xingshiSourceRefs(record) { return Array.isArray(record?.source_refs) ? [...record.source_refs] : []; }
function xingshiRecordSelectable(dataset, definition, record) {
  return xingshiActionAllowed(record.mutation_capabilities, definition.deleteAction) &&
    !xingshiUnconfirmedMutations.has(xingshiMutationKey(xingshiTableScopeKey(), dataset, xingshiRecordId(definition, record)));
}
function xingshiSummaryValue(record, key) {
  if (key === "period") return [record.period_start, record.period_end].filter(Boolean).join(" 至 ");
  if (key === "cognition_summary") return record.short_summary || record.content || "";
  if (key === "member_count") return record.member_count ?? (Array.isArray(record.memberships) ? record.memberships.length : "未确认");
  if (key === "person_label") {
    const identity = record.objective_identity_attributes || {};
    const label = identity.display_name || identity.name || identity["姓名"] || identity.nickname || identity["昵称"];
    if (label) return label;
    return record.channel_identities || record.channel_identity_index || "未记录显示名";
  }
  return record[key];
}
function xingshiPreviewText(value) {
  if (value === null || value === undefined || value === "") return "未记录";
  if (typeof value === "string" || typeof value === "number") return String(value);
  return JSON.stringify(value);
}
function xingshiTableTimestamp(value) {
  const timestamp = typeof value === "string" ? Date.parse(value) : value;
  if (!Number.isSafeInteger(timestamp) || timestamp <= 0 || !Number.isFinite(new Date(timestamp).getTime())) return "未记录";
  return xingshiManualTimestamp(timestamp);
}
function xingshiRecordLabel(definition, record) {
  return xingshiPreviewText(record.title || record.short_summary || record.summary ||
    (definition.exactEditor ? xingshiSummaryValue(record, "person_label") : record.content) || record[definition.id] || record.record_id);
}
function renderXingshiRecordGroups(dataset, definition, body) {
  const labels = new Map(definition.fields.map(([key, label]) => [key, label]));
  const used = new Set(), groups = XINGSHI_TABLE_LAYOUTS[dataset].groups;
  const markup = groups.map(([title, keys]) => {
    const fields = keys.filter((key) => Object.hasOwn(body, key));
    fields.forEach((key) => used.add(key));
    return fields.length ? `<section class="xingshiDetailGroup"><h4>${escapeHtml(title)}</h4><dl>${fields.map((key) => `<div><dt>${escapeHtml(labels.get(key) || (key === "channel_identity_index" ? "受控渠道索引" : key))}</dt><dd>${renderXingshiReadonlyRecordValue(key, body[key])}</dd></div>`).join("")}</dl></section>` : "";
  }).join("");
  const other = Object.fromEntries(Object.entries(body).filter(([key]) => !used.has(key) && key !== "memberships"));
  return markup + `<section class="xingshiDetailGroup"><h4>标识、来源与审计</h4>${BeichenTableFields.renderReadonly(other)}</section>`;
}
function xingshiManualJournalPeriod(record) {
  return Object.hasOwn(record, "origin_run_id") && record.origin_run_id === null;
}
function renderXingshiBusinessEditor(dataset, definition, body) {
  if (definition.exactEditor && isXingshiBeichenSelf(body)) return renderXingshiSelfRelationshipEditor(body);
  const scalarFields = definition.exactEditor
    ? definition.fields.filter(([key]) => ["subjective_affinity", "occurred_week", "long_term_summary", "temporary_notes"].includes(key))
    : definition.fields;
  return `${definition.exactEditor ? BeichenTableFields.renderRelationshipEditor(body) : ""}<div class="xingshiBusinessFields${dataset.endsWith("_journals") ? " xingshiJournalFields" : ""}">${scalarFields.map(([key, label, type]) => {
    const fixedPeriod = ["period_start", "period_end"].includes(key) && !xingshiManualJournalPeriod(body);
    return `<label class="settings-field"><span>${escapeHtml(label)}</span>${fixedPeriod ? `<input data-field="${key}" value="${escapeHtml(body[key] || "")}" readonly>`
      : BeichenTableFields.kind(key) ? BeichenTableFields.render(key, body[key], { label }) : renderXingshiScalarField(body, key, type, label)}</label>`;
  }).join("")}</div>`;
}
function readXingshiBusinessEditor(scope, definition, original = {}, creating = false) {
  if (definition.exactEditor && isXingshiBeichenSelf(original)) return readXingshiSelfRelationshipEditor(scope, original);
  const payload = definition.exactEditor ? BeichenTableFields.readRelationshipEditor(scope) : {};
  for (const [key, , type] of definition.fields) {
    if (definition.exactEditor && !["subjective_affinity", "occurred_week", "long_term_summary", "temporary_notes"].includes(key)) continue;
    const fixedPeriod = ["period_start", "period_end"].includes(key) && !xingshiManualJournalPeriod(original);
    let value = fixedPeriod ? original[key] : readXingshiCell(scope, key, type);
    if (definition.exactEditor) {
      if (xingshiCanonicalJson(value ?? "") === xingshiCanonicalJson(original[key] ?? "")) continue;
      if (key === "temporary_notes" && !String(value || "").trim()) { payload.clear_temporary_notes = true; continue; }
    }
    if (XINGSHI_NULLABLE_FIELDS.has(key) &&
        ((typeof value === "string" && !value.trim()) || (Array.isArray(value) && value.length === 0))) value = null;
    if (!creating && XINGSHI_NULLABLE_FIELDS.has(key)) {
      if (value === null) {
        const previous = original[key];
        if ((Array.isArray(previous) && previous.length > 0) ||
            (typeof previous === "string" && previous.trim()) || typeof previous === "number")
          throw new Error("现有更新合同不支持清空此字段：" + key + "。本次未提交。");
        continue;
      }
      if (xingshiCanonicalJson(value) === xingshiCanonicalJson(original[key])) continue;
    }
    if (!XINGSHI_NULLABLE_FIELDS.has(key) && (value === null || (typeof value === "string" && !value.trim())))
      throw new Error("必填字段不能为空：" + key);
    payload[key] = value;
  }
  return payload;
}

function xingshiFieldValue(record, key, type) {
  const value = record?.[key];
  if (type === "json")
    return value === null || value === undefined
      ? ""
      : JSON.stringify(value, null, 2);
  return value === null || value === undefined ? "" : String(value);
}

function xingshiCellClass(key, type) {
  if (type === "number") return "xingshiCell xingshiCellNumber";
  if (["occurred_week", "period_start", "period_end"].includes(key))
    return "xingshiCell xingshiCellShort";
  return "xingshiCell xingshiCellLong";
}

function renderXingshiScalarField(record, key, type, label = key) {
  const value = xingshiFieldValue(record, key, type),
    attributes = `data-field="${escapeHtml(key)}" aria-label="${escapeHtml(label)}"`;
  if (type === "number")
    return `<input ${attributes} type="number" step="1" min="${key === "subjective_affinity" ? -100 : 1}" max="${key === "subjective_affinity" ? 200 : 100}" value="${escapeHtml(value)}">`;
  if (["occurred_week", "period_start", "period_end", "title", "organization_kind", "domain"].includes(key))
    return `<input ${attributes} type="text" value="${escapeHtml(value)}">`;
  return `<textarea ${attributes}>${escapeHtml(value)}</textarea>`;
}

function readXingshiCell(row, key, type) {
  if (BeichenTableFields.kind(key)) return BeichenTableFields.read(row, key);
  const input = row.querySelector(`[data-field="${key}"]`);
  const text = input.value;
  if (type === "number") {
    if (input.validity?.badInput) throw new Error("数值字段无效：" + key);
    if (text.trim() === "") return null;
    const value = Number(text);
    const min = key === "subjective_affinity" ? -100 : 1, max = key === "subjective_affinity" ? 200 : 100;
    if (!Number.isSafeInteger(value) || value < min || value > max) throw new Error("请输入 " + min + " 至 " + max + " 的整数：" + key);
    return value;
  }
  return text;
}

async function runXingshiPreservingSave({
  savedRow,
  captureOtherDrafts,
  commit,
  refreshAndRestore,
}) {
  const otherDrafts = captureOtherDrafts(savedRow);
  const result = await commit();
  await refreshAndRestore(otherDrafts);
  return result;
}

function renderXingshiDataHostRequired(title) {
  app.innerHTML = `<div class="pageShell"><section class="settings-group" aria-label="${escapeHtml(title)}"><div class="settings-group-body"><div class="xingshiDataUnavailable"><strong>需要易辰桌面</strong><div>请在已登录的易辰桌面中打开此页面。</div></div></div></section></div>`;
  mountV3PageFrame();
}

function requestProtectedSave(title, { warning = "", confirmLabel = "确认保存", initialReason = "", includeReason = true, includeActor = false, initialActorPersonId = "", signal = null } = {}) {
  return new Promise((resolve, reject) => {
    const host = document.createElement("div");
    host.innerHTML = `<dialog class="xModal small xingshiProtectedSave settings-dialog" aria-label="${escapeHtml(title)}"><h3>${escapeHtml(title)}</h3>${warning ? `<p role="note">${escapeHtml(warning)}</p>` : ""}<label>当前核心管理员人物 ID${includeActor ? '<input data-save-actor autocomplete="off" readonly>' : '<output data-save-actor-hint></output>'}</label>${includeReason ? `<label>保存原因<textarea data-save-reason maxlength="512">${escapeHtml(initialReason)}</textarea></label>` : ""}<label>当前核心管理员密码<input data-save-password type="password" autocomplete="current-password"></label><div class="settings-actions"><button data-save-confirm disabled>${escapeHtml(confirmLabel)}</button><button data-save-cancel class="secondary">取消</button></div><div data-save-state class="status" role="status">正在读取当前核心管理员身份...</div></dialog>`;
    document.body.append(host);
    const dialog = host.firstElementChild;
    const scopeKey = () => typeof xingshiFormalDisplayScope === "undefined" ? "" : JSON.stringify(xingshiFormalDisplayScope);
    const expectedScope = scopeKey();
    let ready = false, closed = false;
    const unregisterLeave = typeof registerSettingsHostLeaveGuard === "function"
      ? registerSettingsHostLeaveGuard(() => dialog.open && (dialog.querySelector("[data-save-password]").value
        || (includeReason && dialog.querySelector("[data-save-reason]").value !== initialReason))
        ? { kind: "confirm", message: "保存确认中仍有未提交的输入。" } : null)
      : () => {};
    const close = () => {
      if (closed) return;
      closed = true;
      unregisterLeave();
      signal?.removeEventListener("abort", abort);
      window.removeEventListener("xingshi-formal-display-scope", scopeChanged);
      window.removeEventListener("xingshi-external-access", accessChanged);
      dialog.querySelector("[data-save-password]").value = "";
      dialog.close();
      host.remove();
    };
    const abort = () => { close(); reject(new Error("save_cancelled")); };
    const scopeChanged = () => { if (scopeKey() !== expectedScope) abort(); };
    const accessChanged = () => {
      const blocked = typeof xingshiExternalAccess !== "undefined" && xingshiExternalAccess.dataView() && !xingshiExternalAccess.available();
      dialog.querySelector("[data-save-confirm]").disabled = !ready || blocked;
      if (blocked) dialog.querySelector("[data-save-state]").textContent = xingshiExternalAccess.reason();
      else if (ready) dialog.querySelector("[data-save-state]").textContent = "";
    };
    if (signal?.aborted) { abort(); return; }
    signal?.addEventListener("abort", abort, { once: true });
    window.addEventListener("xingshi-formal-display-scope", scopeChanged);
    window.addEventListener("xingshi-external-access", accessChanged);
    dialog.querySelector("[data-save-cancel]").onclick = () => {
      close();
      reject(new Error("save_cancelled"));
    };
    dialog.oncancel = (event) => {
      event.preventDefault();
      close();
      reject(new Error("save_cancelled"));
    };
    dialog.querySelector("[data-save-confirm]").onclick = () => {
      if (!ready || closed || scopeKey() !== expectedScope ||
          (typeof xingshiExternalAccess !== "undefined" && xingshiExternalAccess.dataView() && !xingshiExternalAccess.available())) return;
      const reason = includeReason ? dialog.querySelector("[data-save-reason]").value.trim() : `用户在星识云图界面${title}`,
        password = dialog.querySelector("[data-save-password]").value,
        actorPersonId = includeActor ? dialog.querySelector("[data-save-actor]").value.trim() : "";
      if (includeActor && !actorPersonId) {
        dialog.querySelector("[data-save-state]").textContent = "当前核心管理员身份不可用，请关闭后重新验证。";
        return;
      }
      if (!reason || !password) {
        dialog.querySelector("[data-save-state]").textContent =
          includeReason ? "请填写保存原因和密码。" : "请填写密码。";
        return;
      }
      close();
      resolve(includeActor ? { reason, password, actorPersonId } : { reason, password });
    };
    dialog.showModal();
    dialog.querySelector(includeReason ? "[data-save-reason]" : "[data-save-password]").focus();
    void (async () => {
      try {
        const response = await beichenGovernanceHostRequest("tool_approval_settings", {}), hint = response?.protected_actor_hint;
        if (closed || scopeKey() !== expectedScope) return;
        if (hint?.schema_version !== 1 || hint.reauth_available !== true ||
            typeof hint.actor_person_id !== "string" || !hint.actor_person_id || hint.actor_person_id.length > 512)
          throw new Error("当前身份没有可用的核心管理员超限验证资格。");
        if (includeActor && initialActorPersonId && initialActorPersonId !== hint.actor_person_id)
          throw new Error("候选中的核心管理员身份与当前身份不一致，请返回核对候选。");
        if (includeActor) dialog.querySelector("[data-save-actor]").value = hint.actor_person_id;
        else dialog.querySelector("[data-save-actor-hint]").textContent = hint.actor_person_id;
        ready = true;
        accessChanged();
      } catch (error) {
        if (!closed) dialog.querySelector("[data-save-state]").textContent = "不能准备超限验证：" + (error.message || String(error));
      }
    })();
  });
}

async function queryXingshiPageAdaptive(dataset, page, queryText = null, organizationId = null) {
  if ((dataset === "social_organization_memberships") !== (typeof organizationId === "string" && organizationId.length > 0))
    throw new Error("成员投影需要精确组织标识。");
  const anchorOffset = (page.page - 1) * page.pageSize;
  let adjustmentNotice = "";
  for (;;) {
    try {
      const result = await xingshiFormalHostRequest("business_query", {
        dataset,
        query_text: queryText,
        ...(organizationId === null ? {} : { organization_id: organizationId }),
        limit: page.pageSize,
        offset: (page.page - 1) * page.pageSize,
        max_output_bytes: 40000,
      });
      if (
        !result ||
        result.dataset !== dataset ||
        !Array.isArray(result.records) ||
        !Number.isSafeInteger(result.total) ||
        result.page_complete !== true
      )
        throw new Error("星识分页读取合同无效");
      return { result, adjustmentNotice };
    } catch (error) {
      const code = String(error?.message || error);
      if (
        !code.includes("business_page_exceeds_output_budget") ||
        page.pageSize <= PAGE_SIZE_OPTIONS[0]
      )
        throw error;
      const smallerSizes = PAGE_SIZE_OPTIONS.filter(
        (size) => size < page.pageSize,
      );
      const smaller = smallerSizes[smallerSizes.length - 1];
      if (!smaller) throw error;
      page.pageSize = smaller;
      page.page = Math.floor(anchorOffset / smaller) + 1;
      adjustmentNotice = `记录较长，已调整每页条数为 ${smaller}；仍从原页面位置显示。`;
    }
  }
}

function xingshiCanonicalJson(value) {
  const ordered = (item) => Array.isArray(item) ? item.map(ordered) : item && typeof item === "object"
    ? Object.fromEntries(Object.keys(item).sort().map((key) => [key, ordered(item[key])])) : item;
  return JSON.stringify(ordered(value));
}

async function submitXingshiBusinessMutation({ dataset, definition, target, action, payload = null, sourceRefs, signal, displayScope }) {
  const scope = target?.display_scope ?? displayScope ?? xingshiTableScopeKey(), create = action === "create", recordId = target?.record_id || "";
  const pendingKey = xingshiMutationKey(scope, dataset, recordId), mutationId = crypto.randomUUID();
  let attempted = false, receiptConfirmed = false, authorization = null, result = null;
  if (xingshiUnconfirmedMutations.has(pendingKey)) throw new Error("此记录已有未确认候选，不能再次发送写入。");
  const checkTarget = (value) => {
    xingshiAssertTableScope(scope);
    if (signal?.aborted) throw new Error("save_cancelled");
    if (definition.readonly || (create && !definition.create) ||
        (!create && !xingshiActionAllowed(value?.mutation_capabilities, action)))
      throw new Error(xingshiActionDenial(value?.mutation_capabilities, action));
  };
  try {
    checkTarget(target);
    if (!Array.isArray(sourceRefs) || sourceRefs.some((item) => typeof item !== "string" || !item) ||
        (!dataset.endsWith("_journals") && sourceRefs.length === 0))
      throw new Error("此操作缺少原合同要求的真实来源记忆，未提交。");
    const context = create ? "新增记录，标识由宿主生成。" :
      `${xingshiRecordLabel(definition, target.record).slice(0, 240)}\n记录：${recordId}\n版本：${target.modified_at}`;
    const effect = action === "delete" ? "将删除这条记录。" : action === "retire" ? "将退役这条认知，不是不留痕的物理删除。"
      : action === "membership_detach" ? "仅移除此组织中的成员关联，不删除人物或其他组织关系。" : "";
    authorization = await requestProtectedSave(`${XINGSHI_MUTATION_LABELS[action]}${definition.title}`, {
      includeReason: false, signal,
      warning: [context, action.startsWith("membership_") ? "关联人物记录：" + payload?.person_record_id : "", effect].filter(Boolean).join("\n"),
      confirmLabel: "验证并" + XINGSHI_MUTATION_LABELS[action],
    });
    if (!create) {
      const fresh = await readXingshiBusinessRecordExact(dataset, recordId, target.modified_at);
      checkTarget(fresh);
      if (fresh.body_sha256 !== target.body_sha256 ||
          xingshiCanonicalJson(fresh.mutation_capabilities) !== xingshiCanonicalJson(target.mutation_capabilities))
        throw new Error("记录或操作能力在验证期间发生变化，请核对最新记录；草稿未改动。");
    }
    checkTarget(target);
    const mutation = { dataset, action, record_id: definition.exactEditor ? null : create ? null : recordId,
      person_id: definition.exactEditor ? target.record.person_id : null,
      expected_modified_at: create ? null : target.modified_at, payload, reason: authorization.reason, source_refs: [...sourceRefs] };
    attempted = true;
    result = await xingshiFormalHostRequest("business_save", { mutation_id: mutationId, password: authorization.password, mutation });
    xingshiAssertTableScope(scope);
    const receipt = result?.receipt, expectedDisposition = { create: "created", update: "updated", delete: "deleted", retire: "retired",
      membership_attach: "membership_attached", membership_update: "membership_updated", membership_detach: "membership_detached" }[action];
    const unchanged = receipt?.disposition === "unchanged" && (action === "update" || action === "membership_update");
    if (!receipt || receipt.dataset !== dataset || receipt.action !== action || receipt.mutation_id !== mutationId ||
        (receipt.disposition !== expectedDisposition && !unchanged) || typeof receipt.record_id !== "string" || !receipt.record_id ||
        (!create && receipt.record_id !== recordId) || (definition.exactEditor && receipt.person_id !== target.record.person_id) ||
        !/^[a-f0-9]{64}$/.test(result.candidate_sha256 || "") || typeof result.reauth_receipt_id !== "string" || !result.reauth_receipt_id)
      throw new Error("保存回执与本次精确候选不匹配。");
    receiptConfirmed = true;
    if (action === "delete" || action === "retire") {
      if (result.readback !== null) throw new Error("移除回执仍包含当前记录，回读尚未确认。");
      return { result, target: null, mutationId };
    }
    const location = result.readback;
    if (!location || location.dataset !== dataset || location.record_id !== receipt.record_id ||
        typeof location.modified_at !== "string" || !location.modified_at ||
        (!create && (unchanged ? location.modified_at !== target.modified_at
          : !(Date.parse(location.modified_at) > Date.parse(target.modified_at)))))
      throw new Error("保存结果缺少与执行回执一致的精确回读定位。");
    const exact = await readXingshiBusinessRecordExact(dataset, location.record_id, location.modified_at);
    if (unchanged && exact.body_sha256 !== target.body_sha256)
      throw new Error("无变化回执与原记录的精确回读不一致。");
    const actual = action.startsWith("membership_")
      ? exact.record.memberships?.find((member) => member.person_record_id === payload.person_record_id) : exact.record;
    if (action === "membership_detach") {
      if (actual) throw new Error("成员关联移除后的回读仍存在该关联。");
    } else {
      if (!actual) throw new Error("保存后的完整记录缺少目标业务内容。");
      for (const [key, value] of Object.entries(payload || {})) {
        if (key === "clear_temporary_notes" && value === true) {
          if (actual.temporary_notes !== null) throw new Error("人物临时备注清空后的回读不一致。");
          continue;
        }
        if (key === "channel_identities" || (action.startsWith("membership_") && key === "person_record_id")) continue;
        if (xingshiCanonicalJson(actual[key] ?? null) !== xingshiCanonicalJson(value ?? null))
          throw new Error("保存回读与提交字段不一致：" + key);
      }
    }
    return { result, target: exact, mutationId, unchanged };
  } catch (error) {
    const code = String(error?.code || error?.message || error), message = String(error?.message || error);
    const safe = new Error(authorization?.password ? message.replaceAll(authorization.password, "[redacted]") : message);
    safe.code = code;
    safe.mutationId = mutationId;
    safe.unconfirmed = attempted && !xingshiDefinitiveMutationRejection(error);
    safe.receiptConfirmed = receiptConfirmed;
    if (safe.unconfirmed) xingshiUnconfirmedMutations.set(pendingKey, { mutationId, dataset, recordId, action, payload,
      expected_modified_at: target?.modified_at || null, receiptConfirmed, readback: receiptConfirmed ? result?.readback : null });
    throw safe;
  } finally { if (authorization) authorization.password = ""; }
}


async function loadXingshiData() {
  if (v3View === "xingshi-notes") return loadXingshiNotebook();
  if (["xingshi-social-permissions", "xingshi-social-members", "xingshi-social-admins", "xingshi-social-governance"].includes(v3View)) return loadGovernance();
  const dataset = XINGSHI_VIEW_DATASETS[v3View] || new URLSearchParams(location.search).get("dataset") || "formal_memory";
  const definition = XINGSHI_TABLE_DEFINITIONS[dataset];
  if (!embedded || window.parent === window) return renderXingshiDataHostRequired(dataset === "formal_memory" ? "正式记忆" : definition?.title || "星识数据");
  if (typeof xingshiFormalWaitForReady !== "undefined") await xingshiFormalWaitForReady();
  if (dataset === "formal_memory") return loadFormalMemoryTable();
  if (!definition) throw new Error("当前星识表没有正式页面合同：" + dataset);
  const page = { page: 1, pageSize: DEFAULT_PAGE_SIZE }, selected = new Map(), layout = XINGSHI_TABLE_LAYOUTS[dataset];
  let query = "", current = null, generation = 0, detailOpen = false, batchOpen = false, loading = false, notice = "";
  const showState = (text) => { const node = byId("xingshiTableState"); if (node) node.textContent = text; };
  const read = async () => {
    const request = ++generation, scope = xingshiTableScopeKey(); loading = true;
    try {
      const loaded = await queryXingshiPageAdaptive(dataset, page, query || null);
      xingshiAssertTableScope(scope); if (request !== generation) return;
      current = loaded.result; notice = loaded.adjustmentNotice; loading = false;
      const visible = new Set(current.records.map((record) => xingshiRecordId(definition, record)));
      for (const id of selected.keys()) {
        if (!visible.has(id) || !xingshiRecordSelectable(dataset, definition, current.records.find((record) => xingshiRecordId(definition, record) === id))) selected.delete(id);
        else selected.set(id, current.records.find((record) => xingshiRecordId(definition, record) === id));
      }
      render();
    } catch (error) {
      if (request !== generation || scope !== xingshiTableScopeKey()) return;
      loading = false;
      showState("读取未完成，保留上次列表：" + error.message);
      throw error;
    }
  };
  const selectionState = () => {
    const rows = current.records, eligible = rows.filter((record) => xingshiRecordSelectable(dataset, definition, record));
    const all = byId("xingshiSelectPage"), button = byId("xingshiBatchRemove");
    if (all) { all.disabled = eligible.length === 0 || loading; all.checked = eligible.length > 0 && eligible.every((record) => selected.has(xingshiRecordId(definition, record))); all.indeterminate = selected.size > 0 && !all.checked; }
    if (button) { button.disabled = selected.size === 0 || loading; button.textContent = `${definition.deleteAction === "retire" ? "退役" : "删除"}所选（${selected.size}）`; }
  };
  const openBatch = () => {
    if (!selected.size || batchOpen || detailOpen) return;
    const entries = [...selected.values()].map((record) => ({ record, state: "待处理", mutationId: "" })), scope = xingshiTableScopeKey();
    const dialog = document.createElement("dialog"); dialog.className = "xModal xingshiRecordDialog xingshiBatchDialog settings-dialog"; dialog.setAttribute("aria-label", "所选记录逐条处理");
    let running = false, stop = false, completed = false, uncertain = false;
    const unregisterLeave = typeof registerSettingsHostLeaveGuard === "function"
      ? registerSettingsHostLeaveGuard(() => running ? { kind: "block", message: "正在逐条提交并核对处理结果。" }
        : uncertain ? { kind: "confirm", message: "所选记录仍有结果待核对。" } : null)
      : () => {};
    batchOpen = true;
    dialog.innerHTML = `<header class="xingshiRecordDialogHeader"><h3>${definition.deleteAction === "retire" ? "退役" : "删除"}明确选中的 ${entries.length} 条记录</h3><button type="button" data-batch-close class="secondary">关闭</button></header><div class="xingshiRecordDialogBody"><p>系统会逐条核对版本并验证密码。中途停止或某条失败，不会撤销已完成的操作。</p><ol class="xingshiBatchResults">${entries.map((entry, index) => `<li><strong>${escapeHtml(xingshiRecordLabel(definition, entry.record))}</strong><small>${escapeHtml(xingshiRecordId(definition, entry.record))}</small><span data-batch-result="${index}">待处理</span></li>`).join("")}</ol></div><footer class="xingshiRecordDialogFooter"><div class="settings-actions"><button type="button" data-batch-start>逐条验证并处理</button><button type="button" data-batch-stop class="secondary" disabled>停止后续处理</button></div><div data-batch-state class="status" role="status"></div></footer>`;
    document.body.append(dialog); dialog.showModal();
    const get = (name) => dialog.querySelector(`[data-batch-${name}]`);
    const close = async () => { if (running) return; unregisterLeave(); dialog.close(); dialog.remove(); batchOpen = false; if (completed) await read(); };
    get("close").onclick = close; dialog.oncancel = (event) => { event.preventDefault(); if (running) stop = true; else void close(); };
    get("stop").onclick = () => { stop = true; get("state").textContent = "正在处理的这一条会继续，其余条目不会再提交。"; };
    get("start").onclick = async () => {
      if (running || completed) return; running = true; get("start").disabled = get("close").disabled = true; get("stop").disabled = false;
      let confirmed = 0, rejected = 0, unconfirmed = 0, cancelled = 0;
      for (const [index, entry] of entries.entries()) {
        if (stop) break;
        const output = dialog.querySelector(`[data-batch-result="${index}"]`), id = xingshiRecordId(definition, entry.record);
        try {
          xingshiAssertTableScope(scope); output.textContent = "读取精确版本...";
          const target = await readXingshiBusinessRecordExact(dataset, id, entry.record.modified_at);
          const saved = await submitXingshiBusinessMutation({ dataset, definition, target, action: definition.deleteAction, sourceRefs: xingshiSourceRefs(target.record) });
          entry.mutationId = saved.mutationId; entry.state = "已确认"; confirmed++; selected.delete(id); output.textContent = "已确认 · " + saved.mutationId;
        } catch (error) {
          entry.mutationId = error.mutationId || "";
          if (error.message === "save_cancelled") { entry.state = "已取消，未发送"; cancelled++; stop = true; }
          else if (error.unconfirmed) { entry.state = error.receiptConfirmed ? "已执行，回读未确认" : "提交结果未确认"; unconfirmed++; uncertain = true; stop = true; }
          else { entry.state = "未执行"; rejected++; }
          output.textContent = entry.state + " · " + error.message + (entry.mutationId ? " · " + entry.mutationId : "");
        }
      }
      completed = true; running = false; get("close").disabled = false; get("stop").disabled = true;
      get("state").textContent = `已确认 ${confirmed} 条，未执行 ${rejected} 条，结果未确认 ${unconfirmed} 条，已取消 ${cancelled} 条，未处理 ${entries.filter((entry) => entry.state === "待处理").length} 条。`;
    };
  };
  const render = () => {
    const selection = Boolean(definition.deleteAction && !definition.readonly);
    app.innerHTML = `<div class="pageShell xingshiBusinessPage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header><section class="settings-group"><header class="settings-group-head xingshiBusinessToolbar"><label class="settings-field"><span>检索</span><input id="xingshiTableSearch" type="search" value="${escapeHtml(query)}"></label><div class="toolbar">${definition.create ? '<button type="button" id="xingshiAddRecord">新增记录</button>' : ""}${selection ? '<button type="button" id="xingshiBatchRemove" class="danger" disabled></button>' : ""}${definition.readonly ? '<span class="statusPill">只读索引</span>' : ""}</div></header><div class="settings-group-body"><div class="settings-table-scroll"><table class="v3Table xingshiSummaryTable"><thead><tr>${selection ? '<th class="xingshiSelectionCell"><input id="xingshiSelectPage" type="checkbox" aria-label="选择本页可处理记录"></th>' : ""}${layout.columns.map(([, label]) => `<th>${escapeHtml(label)}</th>`).join("")}<th>修改时间</th><th>详情</th></tr></thead><tbody id="xingshiTableRows">${current.records.map((record, index) => renderXingshiRecordRow(definition, record, index, dataset)).join("") || `<tr><td colspan="${layout.columns.length + 2 + Number(selection)}">当前页没有记录。</td></tr>`}</tbody></table></div><div id="xingshiTablePager"></div><div id="xingshiTableState" class="status" role="status">${escapeHtml(notice)}</div></div></section></div>`;
    app.querySelectorAll("[data-record-detail]").forEach((button) => { button.onclick = () => {
      if (detailOpen || batchOpen) return; detailOpen = true;
      void openXingshiRecordDialog({ dataset, definition, preview: current.records[Number(button.dataset.recordDetail)], onChanged: read, onClosed: () => { detailOpen = false; } }).catch((error) => showState(error.message));
    }; });
    app.querySelectorAll("[data-record-select]").forEach((input) => {
      const record = current.records[Number(input.dataset.recordSelect)], id = xingshiRecordId(definition, record); input.checked = selected.has(id);
      input.onchange = () => { if (input.checked && xingshiRecordSelectable(dataset, definition, record)) selected.set(id, record); else selected.delete(id); selectionState(); };
    });
    if (selection) {
      byId("xingshiSelectPage").onchange = (event) => { for (const record of current.records) { const id = xingshiRecordId(definition, record); if (event.target.checked && xingshiRecordSelectable(dataset, definition, record)) selected.set(id, record); else selected.delete(id); } render(); };
      byId("xingshiBatchRemove").onclick = openBatch; selectionState();
    }
    if (definition.create) byId("xingshiAddRecord").onclick = () => {
      if (detailOpen || batchOpen) return; detailOpen = true;
      void openXingshiRecordDialog({ dataset, definition, create: true, onChanged: read, onClosed: () => { detailOpen = false; } }).catch((error) => showState(error.message));
    };
    byId("xingshiTableSearch").onchange = (event) => { if (detailOpen || batchOpen) { event.target.value = query; return; } query = event.target.value.trim(); page.page = 1; selected.clear(); void read().catch(() => {}); };
    renderPager(byId("xingshiTablePager"), page, current.total, (next) => { if (detailOpen || batchOpen) throw new Error("请先关闭详情或批次。"); Object.assign(page, next); selected.clear(); return read(); }, { label: "记录" });
    createRefreshController({ refresh: read, hasDraft: () => detailOpen || batchOpen }).bind(app); mountV3PageFrame();
    if (typeof xingshiExternalAccess !== "undefined") xingshiExternalAccess.bindView(() => detailOpen || batchOpen ? undefined : read());
  };
  await read();
}

function createXingshiNotebookReader(viewScope, onBusy = () => {}) {
  let pending = null, closed = false;
  const cancelled = () => { const error = new Error("当前页面或身份已变化，本次笔记读取不再显示。"); error.name = "AbortError"; return error; };
  const cancelPending = () => {
    if (!pending) return;
    pending.cancelled = true;
    pending.resume?.();
    pending = null;
  };
  const dispose = () => {
    closed = true;
    cancelPending();
    window.removeEventListener("pagehide", dispose);
    window.removeEventListener("xingshi-formal-display-scope", cancelPending);
  };
  viewScope.onCleanup(dispose);
  window.addEventListener("pagehide", dispose);
  window.addEventListener("xingshi-formal-display-scope", cancelPending);
  const assertCurrent = read => {
    if (closed || read.cancelled || !viewScope.isCurrent() || read.scope !== xingshiTableScopeKey()) throw cancelled();
  };
  return () => {
    const scope = xingshiTableScopeKey();
    if (pending?.scope === scope) return pending.promise;
    cancelPending();
    const read = { scope, cancelled: false, resume: null, promise: null };
    pending = read;
    read.promise = (async () => {
      for (let attempt = 0; attempt < 3; attempt++) {
        assertCurrent(read);
        try {
          const result = await beichenSettingsHostRequest("notebook_read", {});
          assertCurrent(read);
          return result;
        } catch (error) {
          assertCurrent(read);
          if (error?.code !== "beichen.operation_busy" || attempt === 2) throw error;
          onBusy();
          await new Promise(resolve => {
            const timer = setTimeout(() => read.resume?.(), attempt === 0 ? 250 : 500);
            read.resume = () => { clearTimeout(timer); read.resume = null; resolve(); };
          });
        }
      }
    })().finally(() => { if (pending === read) pending = null; });
    return read.promise;
  };
}

async function loadXingshiNotebook() {
  if (!embedded || window.parent === window) return renderXingshiDataHostRequired("笔记");
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => () => {} };
  if (typeof xingshiFormalWaitForReady !== "undefined") await xingshiFormalWaitForReady();
  if (!viewScope.isCurrent()) return;
  let value = null, source = "configuration", detail = null, readState = "";
  const showReadState = message => {
    if (!viewScope.isCurrent()) return;
    readState = message;
    if (value === null) render();
    else byId("notebookPageState").textContent = message;
  };
  const readNotebook = createXingshiNotebookReader(viewScope, () => showReadState("北辰中枢（AI）正在处理其他操作，正在等待读取主动笔记…"));
  const read = async () => {
    try {
      const fresh = await readNotebook();
      if (!viewScope.isCurrent()) return;
      value = fresh; source = value.prompt?.source || "configuration"; readState = ""; render();
    } catch (error) {
      if (error?.name === "AbortError" || !viewScope.isCurrent()) return;
      if (error?.code !== "beichen.operation_busy") throw error;
      showReadState("北辰中枢（AI）仍在处理其他操作，主动笔记暂未更新。请稍后手动刷新。");
    }
  };
  const open = async (row) => {
    if (detail) return;
    const dialogScope = xingshiTableScopeKey();
    detail = { loading: true };
    try {
      const fresh = await readNotebook();
      xingshiAssertTableScope(dialogScope);
      row = (fresh.rows || []).find((item) => item.field_key === row.field_key);
      if (!row || !Number.isSafeInteger(Number(row.revision))) throw new Error("笔记字段或版本无效。");
    } catch (error) { detail = null; if (viewScope.isCurrent() && error?.name !== "AbortError") byId("notebookPageState").textContent = "未能读取最新笔记：" + error.message; return; }
    const pendingKey = xingshiMutationKey(dialogScope, "active_notebook", row.field_key);
    const dialog = document.createElement("dialog"); let dirty = false, saving = false, uncertain = xingshiUnconfirmedMutations.has(pendingKey), saved = false;
    dialog.className = "xModal xingshiRecordDialog settings-dialog"; dialog.setAttribute("aria-label", row.display_name + "详情"); detail = dialog;
    dialog.innerHTML = `<header class="xingshiRecordDialogHeader"><h3>${escapeHtml(row.display_name)}</h3><button type="button" data-note-close class="secondary">关闭</button></header><div class="xingshiRecordDialogBody"><section class="xingshiDetailGroup"><h4>笔记</h4><label class="settings-field"><span>内容</span><textarea data-note-content>${escapeHtml(row.content || "")}</textarea></label>${row.field_key === "emotion_calibration" ? `<label class="settings-field"><span>情绪原因</span><textarea data-note-reason>${escapeHtml(row.reason || "")}</textarea></label>` : ""}</section><section class="xingshiDetailGroup"><h4>字段与版本</h4><div data-note-metadata></div></section></div><footer class="xingshiRecordDialogFooter"><div class="settings-actions"><button type="button" data-note-save>保存修改</button><button type="button" data-note-discard class="secondary" hidden>放弃笔记修改并关闭</button></div><div data-note-state class="status" role="status"></div></footer>`;
    document.body.append(dialog); dialog.showModal();
    const unregisterLeave = typeof registerSettingsHostLeaveGuard === "function"
      ? registerSettingsHostLeaveGuard(() => saving ? { kind: "block", message: "正在提交并核对笔记修改。" }
        : dirty || uncertain ? { kind: "confirm", message: "笔记详情仍有未保存或待核对的修改。" } : null)
      : () => {};
    const get = (name) => dialog.querySelector(`[data-note-${name}]`);
    const metadata = () => { get("metadata").innerHTML = BeichenTableFields.renderReadonly(Object.fromEntries(Object.entries(row).filter(([key]) => !["content", "reason"].includes(key)))); };
    const toggle = () => { dialog.querySelectorAll("textarea,button").forEach((control) => { control.disabled = saving || uncertain || !xingshiTableDataAvailable(); }); get("close").disabled = get("discard").disabled = saving; };
    window.addEventListener("xingshi-external-access", toggle);
    metadata(); toggle();
    if (uncertain) get("state").textContent = "此字段的上一候选结果未确认，不能重新发送保存。";
    const close = async (discard = false) => { if (saving) return; if (dirty && !discard) { get("state").textContent = "当前修改未保存。"; get("discard").hidden = false; return; } unregisterLeave(); window.removeEventListener("xingshi-external-access", toggle); dialog.close(); dialog.remove(); detail = null; if (saved) await read(); };
    get("close").onclick = () => close(); get("discard").onclick = () => close(true); dialog.oncancel = (event) => { event.preventDefault(); void close(); };
    dialog.addEventListener("input", () => { dirty = true; });
    get("save").onclick = async () => {
      if (saving || uncertain) return;
      let authorization = null, attempted = false;
      const content = get("content").value.trim(), reason = get("reason")?.value.trim() || null;
      saving = true; toggle();
      try {
        xingshiAssertTableScope(dialogScope);
        authorization = await requestProtectedSave("保存主动笔记", { includeReason: false });
        xingshiAssertTableScope(dialogScope); get("state").textContent = "正在保存并回读...";
        await runXingshiPreservingSave({ savedRow: dialog, captureOtherDrafts: () => [], commit: async () => {
          attempted = true;
          const result = await beichenSettingsHostRequest("notebook_save", { field_key: row.field_key, content, reason, expected_revision: Number(row.revision), password: authorization.password });
          xingshiAssertTableScope(dialogScope);
          const actual = ((result.result || result).rows || []).find((item) => item.field_key === row.field_key);
          if (!actual || actual.content !== content || (row.field_key === "emotion_calibration" && (actual.reason || null) !== reason) ||
              !Number.isSafeInteger(Number(actual.revision)) || Number(actual.revision) <= Number(row.revision)) throw new Error("主动笔记保存回读不一致。");
          row = actual; return result;
        }, refreshAndRestore: async () => {} });
        dirty = false; saved = true; get("content").value = row.content; if (get("reason")) get("reason").value = row.reason || ""; metadata(); get("discard").hidden = true; get("state").textContent = "已保存并回读确认。";
      } catch (error) {
        const code = String(error?.code || error?.message || error);
        const message = String(error?.message || code);
        uncertain = attempted && !new Set(["notebook.active_note_revision_conflict", "xingshi.formal.notebook_save_reauth_failed", "xingshi.formal.notebook_save_invalid"]).has(code);
        if (uncertain) xingshiUnconfirmedMutations.set(pendingKey, { field_key: row.field_key, expected_revision: row.revision, content, reason });
        get("state").textContent = error.message === "save_cancelled" ? "已取消验证，草稿仍保留。" :
          (uncertain ? "提交结果未确认，不会自动重复保存。" : "未保存：") + (authorization?.password ? message.replaceAll(authorization.password, "[redacted]") : message);
      } finally { if (authorization) authorization.password = ""; saving = false; toggle(); }
    };
  };
  const render = () => {
    if (!viewScope.isCurrent()) return;
    if (value === null) {
      app.innerHTML = `<div class="pageShell xingshiBusinessPage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header><div id="notebookPageState" class="status" role="status"></div></div>`;
    } else {
    const prompt = value.prompt || {};
    app.innerHTML = `<div class="pageShell xingshiBusinessPage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header><section class="settings-group"><div class="settings-group-body"><div class="settings-table-scroll"><table class="v3Table xingshiSummaryTable xingshiNotebookTable"><thead><tr><th>字段</th><th>内容摘要</th><th>修改时间</th><th>详情</th></tr></thead><tbody>${(value.rows || []).map((row, index) => `<tr><td><strong>${escapeHtml(row.display_name)}</strong></td><td><div class="xingshiRecordPreview">${escapeHtml(row.content || "未记录")}</div></td><td class="xingshiRecordTime" title="${escapeHtml(row.modified_at || "")}">${escapeHtml(xingshiTableTimestamp(row.modified_at))}</td><td class="xingshiRecordActions"><button type="button" data-note-open="${index}" class="secondary">查看</button></td></tr>`).join("")}</tbody></table></div></div></section><section class="settings-group"><header class="settings-group-head"><h3>笔记提示词</h3><label>来源 <select id="notebookPromptSource"><option value="latest">上次实际发送的内容</option><option value="configuration">按当前设置预览</option></select></label></header><div class="settings-group-body"><details><summary>查看完整提示词</summary><textarea class="settingsLargeText" readonly>${escapeHtml(prompt.content || "")}</textarea></details><dl class="xingshiPromptMetadata"><dt>记录时间</dt><dd title="${escapeHtml(prompt.created_at || "")}">${escapeHtml(xingshiTableTimestamp(prompt.created_at))}</dd><dt>Token 预估</dt><dd>${escapeHtml(prompt.token_estimate ?? 0)}</dd><dt>口径</dt><dd>${escapeHtml(prompt.token_estimate_kind || "未报告")}</dd><dt>包含工具 Schema</dt><dd>${prompt.includes_tool_schemas ? "是" : "否"}</dd></dl></div></section><div id="notebookPageState" class="status" role="status"></div></div>`;
    app.querySelectorAll("[data-note-open]").forEach((button) => { button.onclick = () => open(value.rows[Number(button.dataset.noteOpen)]); });
    byId("notebookPromptSource").value = source;
    byId("notebookPromptSource").onchange = async (event) => {
      if (detail) { event.target.value = source; return; }
      const desired = event.target.value;
      try { const prompt = await beichenSettingsHostRequest("prompt_read", { section: "notebook", source: desired, work_mode_id: 1 }); source = desired; value = { ...value, prompt }; render(); }
      catch (error) { event.target.value = source; byId("notebookPageState").textContent = "提示词读取失败：" + error.message; }
    };
    }
    byId("notebookPageState").textContent = readState;
    createRefreshController({ refresh: read, hasDraft: () => Boolean(detail) }).bind(app); mountV3PageFrame();
    if (typeof xingshiExternalAccess !== "undefined") xingshiExternalAccess.bindView(() => detail ? undefined : read());
  };
  await read();
}

async function readXingshiBusinessRecord(dataset, recordId, modifiedAt) {
  return (await readXingshiBusinessRecordExact(dataset, recordId, modifiedAt)).record;
}

async function readXingshiBusinessRecordExact(dataset, recordId, modifiedAt) {
  if (typeof recordId !== "string" || !recordId || typeof modifiedAt !== "string" || !modifiedAt)
    throw new Error("记录缺少精确回读定位，已拒绝显示编辑控件。");
  const lease = typeof xingshiExternalAccess === "undefined" ? null : await xingshiExternalAccess.ensure();
  const displayScope = xingshiTableScopeKey();
  let byteOffset = 0, text = "", totalBytes = null, capabilities;
  const hash = async (bytes) => [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))].map((value) => value.toString(16).padStart(2, "0")).join("");
  for (let part = 0; part < 64; part++) {
    const chunk = await xingshiFormalHostRequest("business_get", {
      dataset,
      record_id: recordId,
      modified_at: modifiedAt,
      byte_offset: byteOffset,
      max_output_bytes: 32768,
    });
    if (lease !== null) xingshiExternalAccess.assertCurrent(lease);
    if (
      !chunk ||
      chunk.dataset !== dataset ||
      chunk.record_id !== recordId ||
      chunk.modified_at !== modifiedAt ||
      chunk.byte_offset !== byteOffset || typeof chunk.chunk_text !== "string" ||
      !Number.isSafeInteger(chunk.total_bytes) || chunk.total_bytes < 1 || chunk.total_bytes > 2097152
    )
      throw new Error("精确回读合同无效");
    const bytes = new TextEncoder().encode(chunk.chunk_text), currentCapabilities = chunk.mutation_capabilities ?? null;
    if (chunk.chunk_bytes !== bytes.byteLength || bytes.byteLength < 1 || bytes.byteLength > 32768 ||
        (part > 0 && (totalBytes !== chunk.total_bytes ||
          xingshiCanonicalJson(capabilities) !== xingshiCanonicalJson(currentCapabilities))))
      throw new Error("完整记录或操作能力在读取期间发生变化，请刷新后重新查看。");
    totalBytes = chunk.total_bytes; capabilities = currentCapabilities;
    text += chunk.chunk_text;
    const next = byteOffset + bytes.byteLength;
    if (chunk.next_offset === null) {
      if (next !== totalBytes)
        throw new Error("完整记录校验失败，未开放编辑。");
      if (lease !== null) xingshiExternalAccess.assertCurrent(lease);
      const record = JSON.parse(text);
      if (!record || typeof record !== "object" || Array.isArray(record) || record.record_id !== recordId)
        throw new Error("完整记录结构或标识无效。");
      xingshiAssertTableScope(displayScope);
      // This local digest compares fresh bodies; the native endpoint does not publish a server digest.
      return { dataset, display_scope: displayScope, record_id: recordId, modified_at: modifiedAt,
        body_sha256: await hash(new TextEncoder().encode(text)), record, mutation_capabilities: capabilities };
    }
    if (
      !Number.isSafeInteger(chunk.next_offset) ||
      chunk.next_offset !== next || next >= totalBytes
    )
      throw new Error("精确回读游标无效");
    byteOffset = chunk.next_offset;
  }
  throw new Error("精确回读超过允许分段数");
}

function renderXingshiReadonlyRecordValue(key, value) {
  return key === "channel_identities"
    ? BeichenTableFields.renderChannels(value)
    : BeichenTableFields.renderReadonly(value);
}

function renderXingshiRecordRow(definition, record, index, dataset) {
  const id = xingshiRecordId(definition, record), layout = XINGSHI_TABLE_LAYOUTS[dataset];
  const selectable = !definition.readonly && definition.deleteAction && xingshiRecordSelectable(dataset, definition, record);
  return `<tr data-record-id="${escapeHtml(id)}" data-record-index="${index}">${definition.deleteAction ? `<td class="xingshiSelectionCell"><input type="checkbox" data-record-select="${index}" aria-label="选择 ${escapeHtml(xingshiRecordLabel(definition, record).slice(0, 160))}" ${selectable ? "" : "disabled"}></td>` : ""}${layout.columns.map(([key]) => `<td><div class="xingshiRecordPreview">${escapeHtml(xingshiPreviewText(xingshiSummaryValue(record, key)))}</div></td>`).join("")}<td class="xingshiRecordTime" title="${escapeHtml(record.modified_at || "")}">${escapeHtml(xingshiTableTimestamp(record.modified_at || record.updated_at_unix_ms))}</td><td class="xingshiRecordActions"><button type="button" data-record-detail="${index}" class="secondary">查看</button></td></tr>`;
}
