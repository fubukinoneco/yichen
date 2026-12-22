const XINGSHI_STRUCTURED_FIELD_KINDS = Object.freeze({
  tags: "string-list",
  objective_relationships: "string-list",
  subjective_relationships: "string-list",
  knowledge_and_experiences: "string-list",
  objective_identity_attributes: "identity-map",
  channel_identities: "channel-patches",
  channel_identity_index: "readonly-map",
  person_relationships: "person-edges",
});

function xingshiStructuredFieldKind(fieldKey) {
  return XINGSHI_STRUCTURED_FIELD_KINDS[fieldKey] || null;
}

function parseXingshiDelimitedList(text) {
  return String(text || "")
    .split(/[\r\n,，]+/)
    .map((item) => item.trim())
    .filter(Boolean);
}

function xingshiStringList(value) {
  return Array.isArray(value)
    ? value.filter((item) => typeof item === "string")
    : [];
}

function renderXingshiStringList(fieldKey, value, label) {
  return `<div class="xStructuredField" data-x-structured-field="${escapeHtml(fieldKey)}" data-x-structured-kind="string-list"><textarea class="xStructuredListInput" data-x-list aria-label="${escapeHtml(label || fieldKey)}，每行或逗号分隔">${escapeHtml(xingshiStringList(value).join("\n"))}</textarea></div>`;
}

function renderXingshiIdentityMap(value) {
  const entries =
    value && typeof value === "object" && !Array.isArray(value)
      ? Object.entries(value)
      : [];
  const rows = entries
    .map(([key, item]) => renderXingshiIdentityRow(key, item, true))
    .join("");
  return `<div class="xStructuredField" data-x-structured-field="objective_identity_attributes" data-x-structured-kind="identity-map"><div class="settings-table-scroll xStructuredTableScroll"><table class="v3Table xStructuredTable"><thead><tr><th>身份属性</th><th>内容</th><th></th></tr></thead><tbody data-x-map-rows>${rows}</tbody></table></div><button type="button" class="secondary iconButton settings-icon-button xStructuredAdd" data-x-add="identity" aria-label="新增身份属性" title="新增身份属性">+</button></div>`;
}

function renderXingshiIdentityRow(key, value, existing) {
  return `<tr data-x-map-row data-x-existing="${existing ? "true" : "false"}"><td><input data-x-map-key value="${escapeHtml(key || "")}" ${existing ? "readonly" : ""} aria-label="身份属性"></td><td><textarea data-x-map-value aria-label="身份内容">${escapeHtml(value || "")}</textarea></td><td>${existing ? "" : xingshiRemoveButton("移除新增身份属性")}</td></tr>`;
}

function renderXingshiChannelGroups(value) {
  const groups = value && typeof value === "object" && !Array.isArray(value)
    ? Object.entries(value) : [];
  const labels = { yichen: "易辰框架", qq: "QQ", wechat: "微信", unclassified: "未分类渠道" };
  return groups.map(([key, group]) => {
    const accounts = Array.isArray(group?.account_ids) ? group.account_ids : [];
    const ids = accounts.map((account) => account.account_id).filter((id) => typeof id === "string");
    return `<section class="xStructuredSection"><h4>${escapeHtml(labels[key] || key)}</h4>${renderXingshiReadonlyMap({ "身份 ID": ids, "昵称": xingshiStringList(group?.nicknames), "参考属性": group?.attributes || {} })}</section>`;
  }).join("") || '<span class="mini">无记录</span>';
}

function renderXingshiChannelPatches(value, currentIndex, currentChannels) {
  const patches = Array.isArray(value) ? value : [];
  const current = currentChannels ? renderXingshiChannelGroups(currentChannels) : renderXingshiReadonlyMap(
    currentIndex || {},
    "当前账号键",
    "当前账号值",
  );
  return `<div class="xStructuredField" data-x-structured-field="channel_identities" data-x-structured-kind="channel-patches"><div class="xStructuredCurrent"><h4>当前渠道身份</h4>${current}</div><div class="settings-table-scroll xStructuredTableScroll"><table class="v3Table xStructuredTable"><thead><tr><th>身份 ID</th><th>操作</th><th>入口域</th><th>稳定端点</th><th>昵称</th><th>参考属性</th><th></th></tr></thead><tbody data-x-channel-rows>${patches.map(renderXingshiChannelRow).join("")}</tbody></table></div><button type="button" class="secondary iconButton settings-icon-button xStructuredAdd" data-x-add="channel" aria-label="新增渠道身份变更" title="新增渠道身份变更">+</button></div>`;
}

function renderXingshiChannelAttribute(key, values) {
  return `<tr data-x-channel-attribute><td><input data-x-attribute-key value="${escapeHtml(key || "")}" aria-label="参考属性名"></td><td><textarea data-x-attribute-values aria-label="参考属性值，每行一项">${escapeHtml(xingshiStringList(values).join("\n"))}</textarea></td><td>${xingshiRemoveButton("移除参考属性")}</td></tr>`;
}

function renderXingshiChannelRow(value) {
  const patch = value && typeof value === "object" ? value : {};
  return `<tr data-x-channel-row><td><input data-x-channel-account value="${escapeHtml(patch.channel_account_id || "")}" aria-label="渠道身份 ID"></td><td><select data-x-channel-action aria-label="渠道身份操作"><option value="upsert"${patch.action === "remove" ? "" : " selected"}>写入</option><option value="remove"${patch.action === "remove" ? " selected" : ""}>移除</option></select></td><td><input data-x-ingress-domain value="${escapeHtml(patch.ingress_domain || "")}" aria-label="入口域"></td><td><input data-x-stable-endpoint value="${escapeHtml(patch.stable_endpoint || "")}" aria-label="稳定端点"></td><td><textarea data-x-channel-nicknames aria-label="渠道昵称，每行一项">${escapeHtml(xingshiStringList(patch.nicknames).join("\n"))}</textarea></td><td><table class="v3Table"><tbody data-x-channel-attributes>${Object.entries(patch.attributes || {}).map(([key, values]) => renderXingshiChannelAttribute(key, values)).join("")}</tbody></table><button type="button" class="secondary iconButton" data-x-add="channel-attribute" aria-label="新增参考属性" title="新增参考属性">+</button></td><td>${xingshiRemoveButton("移除渠道身份变更")}</td></tr>`;
}

function renderXingshiPersonEdges(value) {
  const edges = Array.isArray(value) ? value : [];
  return `<div class="xStructuredField" data-x-structured-field="person_relationships" data-x-structured-kind="person-edges"><div class="settings-table-scroll xStructuredTableScroll"><table class="v3Table xStructuredTable"><thead><tr><th>目标人物编号（PID）</th><th>关系标签</th><th>来源记忆</th><th></th></tr></thead><tbody data-x-edge-rows>${edges.map(renderXingshiPersonEdgeRow).join("")}</tbody></table></div><button type="button" class="secondary iconButton settings-icon-button xStructuredAdd" data-x-add="edge" aria-label="新增人物关系" title="新增人物关系">+</button></div>`;
}

function renderXingshiPersonEdgeRow(value) {
  const edge = value && typeof value === "object" ? value : {};
  return `<tr data-x-edge-row><td><input data-x-target-person value="${escapeHtml(edge.target_person_id || "")}" aria-label="目标人物编号（PID）"></td><td><textarea data-x-relation-labels aria-label="关系标签，每行或逗号分隔">${escapeHtml(xingshiStringList(edge.relation_labels).join("\n"))}</textarea></td><td><textarea data-x-edge-source-refs aria-label="来源记忆，每行一项">${escapeHtml(xingshiStringList(edge.source_refs).join("\n"))}</textarea></td><td>${xingshiRemoveButton("移除人物关系")}</td></tr>`;
}

function xingshiRemoveButton(label) {
  return `<button type="button" class="secondary iconButton" data-x-remove aria-label="${escapeHtml(label)}" title="${escapeHtml(label)}">×</button>`;
}

function renderXingshiStructuredField(fieldKey, value, options = {}) {
  const kind = xingshiStructuredFieldKind(fieldKey);
  if (kind === "string-list")
    return renderXingshiStringList(fieldKey, value, options.label);
  if (kind === "identity-map") return renderXingshiIdentityMap(value);
  if (kind === "channel-patches")
    return renderXingshiChannelPatches(value, options.currentIndex, options.currentChannels);
  if (kind === "readonly-map")
    return renderXingshiReadonlyMap(
      value,
      options.keyLabel,
      options.valueLabel,
    );
  if (kind === "person-edges") return renderXingshiPersonEdges(value);
  return renderXingshiReadonlyStructure(value);
}

function renderXingshiReadonlyMap(
  value,
  keyLabel = "字段",
  valueLabel = "内容",
) {
  const entries =
    value && typeof value === "object" && !Array.isArray(value)
      ? Object.entries(value)
      : [];
  return `<div class="settings-table-scroll xStructuredTableScroll"><table class="v3Table xStructuredTable xStructuredReadonly"><thead><tr><th>${escapeHtml(keyLabel)}</th><th>${escapeHtml(valueLabel)}</th></tr></thead><tbody>${entries.map(([key, item]) => `<tr><th>${escapeHtml(key)}</th><td>${renderXingshiReadonlyStructure(item)}</td></tr>`).join("") || '<tr><td colspan="2" class="mini">无记录</td></tr>'}</tbody></table></div>`;
}

function renderXingshiReadonlyStructure(value, depth = 0) {
  if (value === null || value === undefined)
    return '<span class="mini">-</span>';
  if (Array.isArray(value)) {
    if (value.length === 0) return '<span class="mini">无记录</span>';
    return `<ol class="xStructuredReadonlyList">${value.map((item) => `<li>${renderXingshiReadonlyStructure(item, depth + 1)}</li>`).join("")}</ol>`;
  }
  if (typeof value === "object") {
    if (depth >= 4) return '<span class="mini">结构层级过深</span>';
    return renderXingshiReadonlyMap(value);
  }
  if (typeof value === "boolean") return `<span>${value ? "是" : "否"}</span>`;
  return `<span>${escapeHtml(value)}</span>`;
}

function xingshiStructuredHost(scope, fieldKey) {
  if (scope?.dataset?.xStructuredField === fieldKey) return scope;
  return (
    scope?.querySelector?.(`[data-x-structured-field="${fieldKey}"]`) || null
  );
}

function readXingshiStructuredField(scope, fieldKey) {
  const host = xingshiStructuredHost(scope, fieldKey);
  if (!host) throw new Error("缺少结构化字段：" + fieldKey);
  const kind = host.dataset.xStructuredKind;
  if (kind === "string-list") {
    const items = parseXingshiDelimitedList(
      host.querySelector("[data-x-list]").value,
    );
    return fieldKey === "tags" && items.length === 0 ? null : items;
  }
  if (kind === "identity-map") return readXingshiIdentityMap(host);
  if (kind === "channel-patches") return readXingshiChannelPatches(host);
  if (kind === "person-edges") return readXingshiPersonEdges(host);
  throw new Error("字段为只读结构，不能提交：" + fieldKey);
}

function readXingshiIdentityMap(host) {
  const result = {};
  for (const row of host.querySelectorAll("[data-x-map-row]")) {
    const key = row.querySelector("[data-x-map-key]").value.trim();
    const value = row.querySelector("[data-x-map-value]").value.trim();
    if (!key && !value) continue;
    if (!key || !value) throw new Error("身份属性和值必须同时填写");
    if (Object.prototype.hasOwnProperty.call(result, key))
      throw new Error("身份属性不能重复：" + key);
    result[key] = value;
  }
  return result;
}

function readXingshiChannelPatches(host) {
  const result = [];
  for (const row of host.querySelectorAll("[data-x-channel-row]")) {
    const patch = {
      action: row.querySelector("[data-x-channel-action]").value,
      ingress_domain: row.querySelector("[data-x-ingress-domain]").value.trim(),
      stable_endpoint: row
        .querySelector("[data-x-stable-endpoint]")
        .value.trim(),
      channel_account_id: row
        .querySelector("[data-x-channel-account]")
        .value.trim(),
    };
    const nicknames = row.querySelector("[data-x-channel-nicknames]");
    const aliases = nicknames ? xingshiLines(nicknames.value) : [];
    const attributes = {};
    for (const attribute of row.querySelectorAll?.("[data-x-channel-attribute]") || []) {
      const key = attribute.querySelector("[data-x-attribute-key]").value.trim();
      const values = xingshiLines(attribute.querySelector("[data-x-attribute-values]").value);
      if (!key && !values.length) continue;
      if (!key || !values.length) throw new Error("参考属性名和值必须同时填写");
      if (Object.prototype.hasOwnProperty.call(attributes, key)) throw new Error("参考属性不能重复：" + key);
      Object.defineProperty(attributes, key, { value: values, enumerable: true });
    }
    if (
      !patch.ingress_domain &&
      !patch.stable_endpoint &&
      !patch.channel_account_id &&
      !aliases.length &&
      !Object.keys(attributes).length
    )
      continue;
    if (
      !patch.ingress_domain ||
      !patch.stable_endpoint ||
      !patch.channel_account_id
    )
      throw new Error("渠道身份变更必须完整填写入口域、稳定端点和渠道账号");
    if (patch.action === "remove" && (aliases.length || Object.keys(attributes).length))
      throw new Error("移除渠道身份时不填写昵称或参考属性");
    if (aliases.length) patch.nicknames = aliases;
    if (Object.keys(attributes).length) patch.attributes = attributes;
    result.push(patch);
  }
  return result.length ? result : null;
}

function xingshiLines(value) {
  return [...new Set(String(value || "").split(/\r?\n/).map((item) => item.trim()).filter(Boolean))];
}

function readXingshiPersonEdges(host) {
  const result = [],
    targets = new Set();
  for (const row of host.querySelectorAll("[data-x-edge-row]")) {
    const target = row.querySelector("[data-x-target-person]").value.trim();
    const relationLabels = parseXingshiDelimitedList(
      row.querySelector("[data-x-relation-labels]").value,
    );
    const sourceRefs = parseXingshiDelimitedList(
      row.querySelector("[data-x-edge-source-refs]").value,
    );
    if (!target && relationLabels.length === 0 && sourceRefs.length === 0)
      continue;
    if (!target || relationLabels.length === 0 || sourceRefs.length === 0)
      throw new Error("人物关系必须填写目标人物、关系标签和来源记忆");
    if (targets.has(target)) throw new Error("目标人物不能重复：" + target);
    targets.add(target);
    result.push({
      target_person_id: target,
      relation_labels: relationLabels,
      source_refs: sourceRefs,
    });
  }
  return result;
}

function bindXingshiStructuredFields(scope) {
  scope.addEventListener("click", (event) => {
    const remove = event.target.closest("[data-x-remove]");
    if (remove) {
      remove.closest("tr").remove();
      return;
    }
    const add = event.target.closest("[data-x-add]");
    if (!add) return;
    const host = add.closest("[data-x-structured-field]");
    if (add.dataset.xAdd === "identity")
      host
        .querySelector("[data-x-map-rows]")
        .insertAdjacentHTML(
          "beforeend",
          renderXingshiIdentityRow("", "", false),
        );
    if (add.dataset.xAdd === "channel")
      host
        .querySelector("[data-x-channel-rows]")
        .insertAdjacentHTML("beforeend", renderXingshiChannelRow({}));
    if (add.dataset.xAdd === "channel-attribute")
      add.closest("[data-x-channel-row]").querySelector("[data-x-channel-attributes]")
        .insertAdjacentHTML("beforeend", renderXingshiChannelAttribute("", []));
    if (add.dataset.xAdd === "edge")
      host
        .querySelector("[data-x-edge-rows]")
        .insertAdjacentHTML("beforeend", renderXingshiPersonEdgeRow({}));
  });
}

function renderXingshiRelationshipStructuredEditor(record) {
  const exact = record && typeof record === "object" ? record : {};
  return `<div class="xStructuredEditor" data-x-relationship-editor><section class="xStructuredSection"><h4>客观身份</h4>${renderXingshiIdentityMap(exact.objective_identity_attributes)}</section><section class="xStructuredSection"><h4>关联账号</h4>${renderXingshiChannelPatches([], exact.channel_identity_index, exact.channel_identities)}</section><section class="xStructuredSection"><h4>客观关系</h4>${renderXingshiStringList("objective_relationships", exact.objective_relationships, "客观关系")}</section><section class="xStructuredSection"><h4>主观关系</h4>${renderXingshiStringList("subjective_relationships", exact.subjective_relationships, "主观关系")}</section><section class="xStructuredSection"><h4>共同经历</h4>${renderXingshiStringList("knowledge_and_experiences", exact.knowledge_and_experiences, "共同经历")}</section><section class="xStructuredSection"><h4>人物关系（区分方向）</h4>${renderXingshiPersonEdges(exact.person_relationships)}</section></div>`;
}

const XINGSHI_BEICHEN_SELF_PID = "PID_00000000000000000000000000";
const XINGSHI_BEICHEN_SELF_CHANNEL = "system_internal:module:beichen";

function isXingshiBeichenSelf(record) {
  return record?.record_id === XINGSHI_BEICHEN_SELF_PID && record?.person_id === XINGSHI_BEICHEN_SELF_PID;
}

function renderXingshiSelfRelationshipEditor(record) {
  const channels = Object.fromEntries(Object.entries(record.channel_identities || {}).filter(([key]) => key !== XINGSHI_BEICHEN_SELF_CHANNEL));
  const aliases = xingshiStringList(record.channel_identities?.[XINGSHI_BEICHEN_SELF_CHANNEL]?.nicknames);
  return `<div class="xStructuredEditor"><section class="xStructuredSection"><h4>我自己</h4><label class="settings-field"><span>设置名称</span><output>${escapeHtml(record.objective_identity_attributes?.display_name || "")}</output></label><label class="settings-field"><span>别人喊我的昵称（每行一项）</span><textarea data-x-self-nicknames>${escapeHtml(aliases.join("\n"))}</textarea></label></section><section class="xStructuredSection"><h4>外部渠道身份</h4>${renderXingshiChannelPatches([], {}, channels)}</section></div>`;
}

function readXingshiSelfRelationshipEditor(scope, record) {
  const aliases = xingshiLines(scope.querySelector("[data-x-self-nicknames]").value);
  const current = xingshiStringList(record.channel_identities?.[XINGSHI_BEICHEN_SELF_CHANNEL]?.nicknames);
  const patches = readXingshiStructuredField(scope, "channel_identities") || [];
  if (patches.some((patch) => patch.ingress_domain !== "external_channel")) {
    throw new Error("这里仅可变更外部渠道账号。内置身份保留，可在上方修改昵称。");
  }
  if (aliases.length !== current.length || aliases.some((alias, index) => alias !== current[index])) {
    patches.unshift({ action: "upsert", ingress_domain: "system_internal", stable_endpoint: "module:beichen",
      channel_account_id: "beichen:self", nicknames: aliases });
  }
  return { channel_identities: patches };
}

function readXingshiRelationshipStructuredEditor(scope) {
  const result = {
    objective_identity_attributes: readXingshiStructuredField(
      scope,
      "objective_identity_attributes",
    ),
    objective_relationships: readXingshiStructuredField(
      scope,
      "objective_relationships",
    ),
    subjective_relationships: readXingshiStructuredField(
      scope,
      "subjective_relationships",
    ),
    knowledge_and_experiences: readXingshiStructuredField(
      scope,
      "knowledge_and_experiences",
    ),
    person_relationships: readXingshiStructuredField(
      scope,
      "person_relationships",
    ),
  };
  const channelIdentities = readXingshiStructuredField(
    scope,
    "channel_identities",
  );
  if (channelIdentities) result.channel_identities = channelIdentities;
  return result;
}

function renderXingshiFormalMemoryZonesEditor(zones) {
  const value = zones && typeof zones === "object" ? zones : {};
  const path = value.path || {},
    identity = value.source_identity || {},
    status = value.memory_status || {};
  return `<div class="xStructuredEditor" data-x-memory-zones><section class="xStructuredSection"><h4>固定标识</h4><div class="settings-field-grid"><label class="settings-field"><span>结构版本</span><input value="${escapeHtml(value.zone_schema_version ?? "")}" readonly></label><label class="settings-field"><span>正式记忆 ID</span><input value="${escapeHtml(value.canonical_memory_id || "")}" readonly></label><label class="settings-field"><span>记忆类型</span><input data-x-memory-type value="${escapeHtml(value.memory_type || "")}"></label><label class="settings-field"><span>状态</span><input value="${escapeHtml(status.state || "")}" readonly></label></div></section><section class="xStructuredSection"><h4>路径</h4><div class="settings-field-grid three"><label class="settings-field"><span>入口域</span><input data-x-memory-path="ingress_domain" value="${escapeHtml(path.ingress_domain || "")}"></label><label class="settings-field"><span>稳定端点</span><input data-x-memory-path="stable_endpoint" value="${escapeHtml(path.stable_endpoint || "")}"></label><label class="settings-field"><span>活动范围</span><input data-x-memory-path="activity_scope" value="${escapeHtml(path.activity_scope || "")}"></label></div></section><section class="xStructuredSection"><h4>来源身份</h4>${renderXingshiReadonlyMap(identity)}</section><section class="xStructuredSection"><h4>正文分块</h4>${renderXingshiReadonlyStructure(value.body_parts)}</section><section class="xStructuredSection"><h4>关系</h4>${renderXingshiReadonlyStructure(value.relations)}</section><section class="xStructuredSection"><h4>状态报告</h4>${renderXingshiReadonlyStructure(status.objective_report)}</section></div>`;
}

function readXingshiFormalMemoryZonesEditor(scope, original) {
  const path = {};
  for (const input of scope.querySelectorAll("[data-x-memory-path]"))
    path[input.dataset.xMemoryPath] = input.value.trim();
  return {
    ...original,
    path,
    memory_type: scope.querySelector("[data-x-memory-type]").value.trim(),
  };
}

globalThis.BeichenTableFields = Object.freeze({
  kind: xingshiStructuredFieldKind,
  parseList: parseXingshiDelimitedList,
  render: renderXingshiStructuredField,
  read: readXingshiStructuredField,
  bind: bindXingshiStructuredFields,
  renderReadonly: renderXingshiReadonlyStructure,
  renderChannels: renderXingshiChannelGroups,
  renderRelationshipEditor: renderXingshiRelationshipStructuredEditor,
  readRelationshipEditor: readXingshiRelationshipStructuredEditor,
  renderMemoryZonesEditor: renderXingshiFormalMemoryZonesEditor,
  readMemoryZonesEditor: readXingshiFormalMemoryZonesEditor,
});
