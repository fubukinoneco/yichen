async function loadSequence() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true };
  const guideQuery = new URLSearchParams(location.search);
  if (v3View === "sequence-canvas" && guideQuery.has("guide")) {
    return renderStandardGuidancePage(guideQuery.get("guide"), guideQuery.get("purpose"));
  }
  const scope = await sequencePackageReadyScope();
  const isCurrent = () => viewScope.isCurrent() && sequencePackageScopeCurrent(scope);
  if (!isCurrent()) return;
  const value = { resources: await api("/api/sequence/resources") };
  if (!isCurrent()) return;
  if (v3View === "sequence-development") return renderSequenceDevelopment(value.resources, isCurrent);
  if (v3View === "sequence-home" || !value.resources?.views) return renderSequenceHome(value, isCurrent);
  return renderSequenceResources(value.resources, isCurrent, v3View === "sequence-canvas" ? "skills" : "tools");
}

const SEQUENCE_CATEGORY_LABELS = { tools: "普通工具", mcp: "MCP", skills: "技能（Skill）" };

function sequenceCountTabs(resources, selected = "") {
  return `<div class="sequenceResourceTabs" role="group" aria-label="序轨资源">${Object.entries(SEQUENCE_CATEGORY_LABELS).map(([id, label]) =>
    `<button type="button" class="secondary" data-category="${id}" aria-pressed="${id === selected}"><span>${label}</span><strong>${escapeHtml(resources.summary?.counts?.[id] ?? "-")}</strong></button>`).join("")}</div>`;
}

async function renderSequenceOverview(resources, isCurrent) {
  app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    <section class="standardGuidanceEntries" id="standardGuidanceEntrypoints" aria-label="标准运行指南"></section>
    <section class="settings-group"><header class="settings-group-head"><h3>资源总览</h3></header><div id="sequenceCategories" class="settings-group-body">${sequenceCountTabs(resources)}</div></section>
    <div id="sequenceMonitoring"></div>
    <section class="settings-group"><header class="settings-group-head"><div><h3>工具提示词</h3><p id="sequencePromptMeta" role="status"></p></div><label class="settings-field"><span>来源</span><select id="sequencePromptSource"><option value="configuration">按当前设置预览</option><option value="latest">上次实际发送的内容</option></select></label></header><div class="settings-group-body"><textarea id="sequencePrompt" class="settingsLargeText" readonly></textarea><div id="sequenceToken" class="summaryGrid"></div></div></section></div>`;
  void mountStandardGuidanceEntrypoints(byId("standardGuidanceEntrypoints"), undefined, isCurrent);
  if (typeof mountSequenceOverviewAlerts === "function") {
    void mountSequenceOverviewAlerts(byId("sequenceMonitoring"), isCurrent);
  }
  for (const button of byId("sequenceCategories").querySelectorAll("[data-category]")) {
    button.onclick = () => renderSequenceResources(resources, isCurrent, button.dataset.category);
  }
  let reads = 0;
  const text = byId("sequencePrompt"), status = byId("sequencePromptMeta"), source = byId("sequencePromptSource");
  const showPrompt = async () => {
    const read = ++reads;
    const current = () => isCurrent() && read === reads && text.isConnected;
    text.value = "";
    status.textContent = "正在读取…";
    try {
      const prompt = await sequencePromptProjection(source.value);
      if (!current()) return;
      text.value = String(prompt.content || "");
      status.textContent = prompt.state === "available" ? (prompt.created_at || "") : "提示词暂不可用";
      byId("sequenceToken").textContent = prompt.token_estimate == null ? "" : `估算 ${prompt.token_estimate} tokens`;
    } catch (error) {
      if (current()) status.textContent = error.message || "提示词暂不可用";
    }
  };
  source.onchange = showPrompt;
  createRefreshController({ refresh: () => loadSequence() }).bind(app);
  mountV3PageFrame();
  await showPrompt();
}

function renderSequenceResources(initial, viewCurrent, category = "tools") {
  let page = initial, offset = 0, generation = 0, selected = null;
  app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    <div id="sequenceCategories">${sequenceCountTabs(initial, category)}</div>
    <section class="settings-group"><div class="masterDetail sequenceResourceLayout"><aside class="masterPane"><label class="settings-field"><span>搜索本页</span><input id="sequenceResourceSearch" type="search"></label><div id="sequenceDetailList" class="masterList"></div><div class="sequenceResourcePager"><button type="button" id="sequencePrev" class="secondary" title="上一页" aria-label="上一页">‹</button><span id="sequenceResourcePage" role="status"></span><button type="button" id="sequenceNext" class="secondary" title="下一页" aria-label="下一页">›</button></div></aside><section id="sequenceDetailBody" class="detailPane" aria-live="polite"></section></div></section></div>`;
  const tabs = byId("sequenceCategories"), input = byId("sequenceResourceSearch"), list = byId("sequenceDetailList"), details = byId("sequenceDetailBody");
  const previous = byId("sequencePrev"), next = byId("sequenceNext"), pageText = byId("sequenceResourcePage");
  const isCurrent = () => viewCurrent() && tabs.isConnected;
  const select = async (row) => {
    const read = ++generation;
    const current = () => isCurrent() && generation === read;
    selected = row.identity;
    drawRows();
    if (category !== "skills") {
      details.innerHTML = `<h3>${escapeHtml(row.name)}</h3><div class="sequenceResourceIdentity">${escapeHtml(row.identity.ref_id)}</div><p>${escapeHtml(row.description)}</p>
        ${category === "mcp" && row.workbench_pin ? `<dl class="sequenceResourceIdentity"><dt>版本</dt><dd>${escapeHtml(row.identity.version)}</dd>
          <dt>工作台依赖校验值</dt><dd><code>${escapeHtml(row.workbench_pin)}</code></dd></dl>` : ""}`;
      return;
    }
    details.textContent = "正在读取…";
    try {
      const query = sequenceSelectionQuery(row.identity, { expected: page.snapshot_hash });
      const detail = await api(`/api/sequence/skill?${query}`);
      if (!current() || !sameSequenceIdentity(detail.identity, selected)) return;
      mountSequenceSkillViews(details, detail, current);
    } catch (error) {
      if (current()) details.textContent = "此技能版本当前无法使用，请刷新资源列表。";
    }
  };
  const drawRows = () => {
    const rows = page.views?.[category] || [];
    const search = input.value.trim().toLocaleLowerCase();
    const visible = rows.filter(row => !search || [row.name, row.identity.ref_id, row.description].some(text => String(text).toLocaleLowerCase().includes(search)));
    list.innerHTML = visible.map((row, index) => `<button type="button" data-row="${index}" ${sameSequenceIdentity(row.identity, selected) ? 'aria-current="true"' : ""}><strong>${escapeHtml(row.name)}</strong><span>${escapeHtml(row.identity.ref_id)}</span></button>`).join("") || '<div class="settings-empty">没有匹配项</div>';
    for (const button of list.querySelectorAll("[data-row]")) {
      button.onclick = () => {
        const row = visible[Number(button.dataset.row)];
        if (!sameSequenceIdentity(row.identity, selected)) void select(row);
      };
    }
  };
  const draw = () => {
    drawRows();
    tabs.innerHTML = sequenceCountTabs(page, category);
    const meta = page.pages?.[category];
    previous.disabled = offset === 0;
    next.disabled = meta?.next_offset == null;
    pageText.textContent = meta?.total ? `${offset + 1}–${Math.min(offset + meta.limit, meta.total)} / ${meta.total}` : "0";
    details.textContent = category === "skills" ? "选择一项技能" : "选择一项资源";
    for (const button of tabs.querySelectorAll("[data-category]")) {
      button.onclick = () => {
        const nextCategory = button.dataset.category;
        if (nextCategory !== category) void openPage(nextCategory, 0);
      };
    }
  };
  async function openPage(group, from) {
    const read = ++generation;
    previous.disabled = next.disabled = true;
    selected = null;
    details.textContent = "";
    if (!from && initial.views[group] && initial.pages[group]?.offset === 0) {
      page = initial;
    } else {
      try {
        const query = new URLSearchParams({ view: group, offset: from, expected: initial.snapshot_hash });
        const result = await api(`/api/sequence/resources?${query}`);
        if (!isCurrent() || read !== generation) return;
        if (result.snapshot_hash !== initial.snapshot_hash) throw new Error("Snapshot changed");
        page = result;
      } catch (_) {
        if (!isCurrent() || read !== generation) return;
        list.innerHTML = "";
        pageText.textContent = "资源已更新，请刷新";
        return;
      }
    }
    category = group;
    offset = from;
    input.value = "";
    draw();
  }
  input.oninput = drawRows;
  previous.onclick = () => openPage(category, Math.max(0, offset - (page.pages[category]?.limit || 100)));
  next.onclick = () => openPage(category, page.pages[category].next_offset);
  createRefreshController({ refresh: () => loadSequence() }).bind(app);
  draw();
  mountV3PageFrame();
}

const sequenceTools = (value) => value.tool_system?.registry?.tools || [];
const sequencePackages = (value) => value.tool_system?.registry?.packages || [];
const sequenceToolName = (tool) => tool.display_name || tool.llm_name || tool.capability_id;

async function sequencePromptProjection(source = "configuration") {
  const payload = { section: "tool_navigation", source, work_mode_id: 1 };
  const desktopHostAvailable = embedded && window.parent !== window;
  if (desktopHostAvailable)
    return beichenSettingsHostRequest("prompt_read", payload);
  if (source !== "configuration")
    throw new Error("请在已登录的易辰桌面查看上次实际发送的内容");
  return api(
    "/api/hub/prompts?section=tool_navigation&source=configuration&work_mode_id=1",
  );
}

function buildSequenceCapabilityTree(value, query = "") {
  const packages = sequencePackages(value),
    tools = sequenceTools(value),
    packageById = new Map();
  for (const item of packages) {
    if (!item?.package_id || packageById.has(item.package_id)) continue;
    packageById.set(item.package_id, {
      id: item.package_id,
      label: item.display_name || item.package_id,
      description: item.description || "",
      children: [],
      tools: [],
      protocols: [],
      directory_order: item.directory_order,
    });
  }
  const roots = [];
  for (const item of packages) {
    const node = packageById.get(item.package_id);
    if (!node) continue;
    const parent = packageById.get(item.parent_package_id);
    if (parent && parent !== node) parent.children.push(node);
    else roots.push(node);
  }
  const unassigned = [];
  for (const tool of tools) {
    const owner = packageById.get(tool.package_id);
    if (owner) owner.tools.push(tool);
    else unassigned.push(tool);
  }
  if (unassigned.length)
    roots.unshift({
      id: "sequence.core",
      label: "基础与内部能力",
      description: "不归属行为包的基础发现、请求与内部维护能力。",
      children: [],
      tools: unassigned,
      protocols: [],
    });
  const protocols = Array.isArray(value.protocols) ? value.protocols : [];
  if (protocols.length)
    roots.unshift({
      id: "sequence.protocols",
      label: "序轨当前能力",
      description: "当前已注册的正式能力协议。",
      children: [],
      tools: [],
      protocols: protocols.slice(),
    });
  const compare = (left, right) =>
    String(left.label || sequenceToolName(left)).localeCompare(
      String(right.label || sequenceToolName(right)),
      "zh-CN",
    );
  const sortTree = (node) => {
    sortDirectory(node.children).forEach(sortTree);
    sortDirectory(node.tools);
    node.protocols.sort((left, right) =>
      String(left.protocol_name || left.protocol_id).localeCompare(
        String(right.protocol_name || right.protocol_id),
        "zh-CN",
      ),
    );
  };
  const sortDirectory = (items) => {
    items.sort(compare);
    const slots = [], ordered = [];
    items.forEach((item, index) => {
      if (Number.isInteger(item.directory_order)) {
        slots.push(index);
        ordered.push(item);
      }
    });
    ordered.sort((left, right) => left.directory_order - right.directory_order || compare(left, right));
    slots.forEach((slot, index) => { items[slot] = ordered[index]; });
    return items;
  };
  sortDirectory(roots).forEach(sortTree);
  const needle = query.trim().toLowerCase();
  if (!needle) return roots;
  const toolMatches = (tool) =>
    JSON.stringify([
      tool.behavior_path,
      tool.llm_name,
      tool.display_name,
      tool.capability_id,
      tool.description,
      tool.exposure_mode,
      tool.access_profile,
    ])
      .toLowerCase()
      .includes(needle);
  const protocolMatches = (protocol) =>
    JSON.stringify([
      protocol.protocol_id,
      protocol.protocol_name,
      protocol.description,
      protocol.nodes?.map((node) => [node.node_id, node.title]),
    ])
      .toLowerCase()
      .includes(needle);
  const filterNode = (node) => {
    const selfMatches = JSON.stringify([
      node.id,
      node.label,
      node.description,
    ])
      .toLowerCase()
      .includes(needle);
    const children = node.children.map(filterNode).filter(Boolean);
    const matchingTools = node.tools.filter(toolMatches);
    const matchingProtocols = node.protocols.filter(protocolMatches);
    if (
      !selfMatches &&
      !children.length &&
      !matchingTools.length &&
      !matchingProtocols.length
    )
      return null;
    return {
      ...node,
      children: selfMatches ? node.children : children,
      tools: selfMatches ? node.tools : matchingTools,
      protocols: selfMatches ? node.protocols : matchingProtocols,
    };
  };
  return roots.map(filterNode).filter(Boolean);
}

function countSequenceTreeCapabilities(node) {
  return (
    node.tools.length +
    node.protocols.length +
    node.children.reduce(
      (total, child) => total + countSequenceTreeCapabilities(child),
      0,
    )
  );
}

async function renderSequenceHome(value, isCurrent = () => true) {
  if (value.resources?.views) return renderSequenceOverview(value.resources, isCurrent);
  const tools = sequenceTools(value),
    packages = sequencePackages(value),
    protocols = Array.isArray(value.protocols) ? value.protocols : [],
    rootPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE },
    nodePages = new Map(),
    expanded = new Set();
  let query = "",
    promptSource = "configuration";
  app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    <section class="standardGuidanceEntries" id="standardGuidanceEntrypoints" aria-label="标准运行指南"></section>
    <section class="settings-group"><header class="settings-group-head"><div><h3>工具树</h3><p>${packages.length} 个包节点 · ${tools.length} 项工具 · ${protocols.length} 项序轨能力</p></div><label class="settings-field"><span>搜索</span><input id="sequenceSearch" type="search" placeholder="工具、能力或路径"></label></header><div class="settings-group-body"><div id="sequenceToolTree" class="sequenceToolTree"></div><div id="sequenceHomePager"></div></div></section>
    <section class="settings-group"><header class="settings-group-head"><div><h3>工具提示词</h3><p id="sequencePromptMeta" class="muted"></p></div><label class="settings-field"><span>来源</span><select id="sequencePromptSource"><option value="configuration">按当前设置预览</option><option value="latest">上次实际发送的内容</option></select></label></header><div class="settings-group-body"><textarea id="sequencePrompt" class="settingsLargeText" readonly></textarea><div id="sequenceToken" class="summaryGrid"></div></div></section></div>`;
  void mountStandardGuidanceEntrypoints(byId("standardGuidanceEntrypoints"), undefined, isCurrent);
  const toolMarkup = (tool) =>
    `<article class="sequenceCapabilityLeaf"><header><strong>${escapeHtml(sequenceToolName(tool))}</strong><span class="statusPill">${escapeHtml(tool.exposure_mode || "未报告")}</span></header><div class="mini">${escapeHtml(tool.llm_name || tool.capability_id)}</div><div class="mini">${escapeHtml((tool.behavior_path || []).join(" / ") || tool.capability_id)}</div><p>${escapeHtml(tool.description || "")}</p><footer><span>${escapeHtml(tool.access_profile || "-")}</span><span>${escapeHtml(tool.side_effect || "-")}</span></footer></article>`;
  const protocolMarkup = (protocol) => protocol.standard_guidance
    ? standardGuidanceProtocolMarkup(protocol)
    : `<article class="sequenceCapabilityLeaf sequenceProtocolLeaf"><header><strong>${escapeHtml(protocol.protocol_name || protocol.protocol_id)}</strong><span class="statusPill">正式协议</span></header><div class="mini">${escapeHtml(protocol.protocol_id)}</div><p>${escapeHtml(protocol.description || "")}</p><footer><span>${Number(protocol.nodes?.length || 0)} 个节点</span><span>${Number(protocol.bindings?.length || 0)} 条连接</span></footer></article>`;
  const nodeMarkup = (node, depth = 0) => {
    const count = countSequenceTreeCapabilities(node),
      open = Boolean(query) || expanded.has(node.id),
      state = nodePages.get(node.id) || {
        page: 1,
        pageSize: DEFAULT_PAGE_SIZE,
      },
      entries = [
        ...node.protocols.map((item) => ({ kind: "protocol", item })),
        ...node.tools.map((item) => ({ kind: "tool", item })),
      ],
      normalized = normalizePageState(state, entries.length),
      start = (normalized.page - 1) * normalized.pageSize;
    nodePages.set(node.id, state);
    return `<details class="sequenceTreeNode" data-sequence-package="${escapeHtml(node.id)}" data-depth="${depth}" ${open ? "open" : ""}><summary><span class="sequenceTreeChevron" aria-hidden="true">›</span><span><strong>${escapeHtml(node.label)}</strong><small>${escapeHtml(node.description)}</small></span><span class="sequenceTreeCount">${count} 项能力</span></summary><div class="sequenceTreeBranch">${node.children.map((child) => nodeMarkup(child, depth + 1)).join("")}${entries.length ? `<div class="sequenceCapabilityLeaves">${entries.slice(start, start + normalized.pageSize).map((entry) => (entry.kind === "protocol" ? protocolMarkup(entry.item) : toolMarkup(entry.item))).join("")}</div>${entries.length > state.pageSize ? `<div data-sequence-node-pager="${escapeHtml(node.id)}"></div>` : ""}` : ""}</div></details>`;
  };
  const renderTree = () => {
    const roots = buildSequenceCapabilityTree(value, query),
      normalized = normalizePageState(rootPage, roots.length),
      start = (normalized.page - 1) * normalized.pageSize;
    byId("sequenceToolTree").innerHTML =
      roots.length
        ? roots
            .slice(start, start + normalized.pageSize)
            .map((node) => nodeMarkup(node))
            .join("")
        : '<div class="settings-empty">没有匹配项。</div>';
    byId("sequenceToolTree")
      .querySelectorAll("details[data-sequence-package]")
      .forEach((details) => {
        details.ontoggle = () => {
          if (details.open) expanded.add(details.dataset.sequencePackage);
          else expanded.delete(details.dataset.sequencePackage);
        };
      });
    for (const node of roots) bindNodePagers(node);
    renderPager(
      byId("sequenceHomePager"),
      rootPage,
      roots.length,
      (next) => {
        Object.assign(rootPage, next);
        renderTree();
      },
      { label: "根节点" },
    );
  };
  const bindNodePagers = (node) => {
    const host = [...byId("sequenceToolTree").querySelectorAll(
      "[data-sequence-node-pager]",
    )].find((item) => item.dataset.sequenceNodePager === node.id);
    if (host) {
      const state = nodePages.get(node.id);
      renderPager(
        host,
        state,
        node.tools.length + node.protocols.length,
        (next) => {
          Object.assign(state, next);
          expanded.add(node.id);
          renderTree();
        },
        { label: "本节点能力" },
      );
    }
    node.children.forEach(bindNodePagers);
  };
  let promptRead = 0;
  const renderPrompt = async () => {
    const attempt = ++promptRead, source = promptSource;
    const mayDisplay = () => isCurrent() && attempt === promptRead;
    byId("sequencePromptMeta").textContent = "正在读取...";
    try {
      const prompt = await sequencePromptProjection(source);
      if (!mayDisplay()) return;
      byId("sequencePrompt").value = String(prompt.content || "");
      byId("sequencePromptMeta").textContent =
        prompt.state === "available"
          ? `${source === "latest" ? "上次实际发送的内容" : "按当前设置预览"} · ${prompt.created_at || "未记录"}`
          : `不可用 · ${prompt.reason_code || "未说明"}`;
      byId("sequenceToken").innerHTML =
        `<div class="summaryItem"><span>片段预估</span><strong>${escapeHtml(prompt.token_estimate ?? 0)}</strong></div><div class="summaryItem"><span>估算口径</span><strong>${escapeHtml(prompt.token_estimate_kind || "未报告")}</strong></div><div class="summaryItem"><span>包含工具 Schema</span><strong>${prompt.includes_tool_schemas ? "是" : "否"}</strong></div>`;
    } catch (error) {
      if (!mayDisplay()) return;
      byId("sequencePrompt").value = "";
      byId("sequencePromptMeta").textContent = error.message || String(error);
    }
  };
  byId("sequenceSearch").oninput = (event) => {
    query = event.target.value;
    rootPage.page = 1;
    renderTree();
  };
  byId("sequencePromptSource").onchange = (event) => {
    promptSource = event.target.value;
    renderPrompt();
  };
  createRefreshController({ refresh: () => loadSequence() }).bind(app);
  renderTree();
  mountV3PageFrame();
  await renderPrompt();
}

function renderSequenceDetails(value) {
  const entries = sequenceDetailEntries(value),
    page = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  let query = "";
  app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    <section class="settings-group"><header class="settings-group-head"><label class="settings-field"><span>搜索</span><input id="sequenceDetailSearch" type="search"></label></header><div class="settings-group-body"><div class="masterDetail"><aside class="masterPane"><div id="sequenceDetailList" class="masterList"></div><div id="sequenceDetailPager"></div></aside><section id="sequenceDetailBody" class="detailPane"><div class="settings-empty">选择一项能力查看定义。</div></section></div></div></section></div>`;
  const render = () => {
    const filtered = entries.filter(
      (item) =>
        !query ||
        JSON.stringify(item).toLowerCase().includes(query.toLowerCase()),
    );
    const normalized = normalizePageState(page, filtered.length),
      start = (normalized.page - 1) * normalized.pageSize;
    byId("sequenceDetailList").innerHTML =
      filtered
        .slice(start, start + normalized.pageSize)
        .map(
          (item, index) =>
            `<button data-tool-index="${start + index}"><strong>${escapeHtml(item.name)}</strong><span>${escapeHtml(item.kind === "candidate" ? "已导入 · 未登记" : item.kind)} · ${escapeHtml(item.id)}</span></button>`,
        )
        .join("") || '<div class="settings-empty">没有匹配项。</div>';
    byId("sequenceDetailList")
      .querySelectorAll("[data-tool-index]")
      .forEach(
        (button) =>
          (button.onclick = () => {
            const entry = filtered[Number(button.dataset.toolIndex)], item = entry.item;
            byId("sequenceDetailBody").innerHTML =
              `<section class="settings-group"><header class="settings-group-head"><h3>${escapeHtml(entry.name)}</h3><button id="sequenceExportPackage" ${item.state === "invalid" ? "disabled" : ""}>导出标准包</button></header><p id="sequencePackageStatus" role="status" aria-live="polite"></p><div class="v3DefinitionGrid">${Object.entries(
                item,
              )
                .map(
                  ([key, val]) =>
                    `<div><span>${escapeHtml(key)}</span><pre>${escapeHtml(typeof val === "string" ? val : JSON.stringify(val, null, 2))}</pre></div>`,
                )
                .join(
                  "",
                )}</div></section><section class="v3ReadonlyBlock"><strong>通过北辰中枢（AI）对话导入</strong><span>将标准包作为对话附件交给该 AI。导入后不一定能运行，请分别确认是否已登记、运行环境是否就绪、是否已获授权。</span></section>`;
            byId("sequenceExportPackage").onclick = () => exportSequencePackage(entry, byId("sequenceExportPackage"), byId("sequencePackageStatus"));
          }),
      );
    renderPager(
      byId("sequenceDetailPager"),
      page,
      filtered.length,
      (next) => {
        Object.assign(page, next);
        render();
      },
      { label: "能力" },
    );
  };
  byId("sequenceDetailSearch").oninput = (event) => {
    query = event.target.value;
    page.page = 1;
    render();
  };
  createRefreshController({ refresh: () => loadSequence() }).bind(app);
  render();
  mountV3PageFrame();
}

function renderSequenceCanvas(value) {
  const protocols = value.protocols || [];
  let selectedId = protocols[0]?.protocol_id || null,
    zoom = 1,
    panX = 0,
    panY = 0,
    panning = null;
  app.innerHTML = `<div class="pageShell sequenceReadPage"><header class="settings-page-actions"><p class="settings-status">正式协议只读；人工构建与本地模拟已关闭。</p>${refreshToolbarMarkup()}</header>
    <div class="sequenceReadToolbar"><label>协议 <select id="sequenceProtocolSelect">${protocols.map((item) => `<option value="${escapeHtml(item.protocol_id)}">${escapeHtml(item.protocol_name || item.protocol_id)}</option>`).join("")}</select></label><button id="sequenceZoomOut" class="secondary iconButton settings-icon-button" title="缩小">−</button><button id="sequenceZoomReset" class="secondary">100%</button><button id="sequenceZoomIn" class="secondary iconButton settings-icon-button" title="放大">+</button><button disabled title="当前仅允许北辰中枢构建">新建协议</button><button disabled title="当前仅允许北辰中枢构建">管理接口</button></div>
    <div class="sequenceReadLayout"><div id="sequenceViewport" class="sequenceViewport"><div id="sequenceCanvas" class="sequenceCanvas"></div></div><aside id="sequenceDocument" class="sequenceDocument"></aside></div></div>`;
  const standardGuide = createStandardGuidanceCanvasController({
    canvas: byId("sequenceCanvas"),
    documentHost: byId("sequenceDocument"),
    viewport: byId("sequenceViewport"),
    onSelectRoot: (identifier) => {
      selectedId = identifier;
      byId("sequenceProtocolSelect").value = identifier;
    },
  });
  const current = () =>
    protocols.find((item) => item.protocol_id === selectedId) || null;
  const positions = (protocol) =>
    Object.fromEntries(
      (protocol.nodes || []).map((node, index) => [
        node.node_id,
        { x: 80 + (index % 3) * 330, y: 80 + Math.floor(index / 3) * 190 },
      ]),
    );
  const apply = () => {
    byId("sequenceCanvas").style.transform =
      `translate(${panX}px,${panY}px) scale(${zoom})`;
    byId("sequenceZoomReset").textContent = Math.round(zoom * 100) + "%";
  };
  const render = () => {
    const protocol = current();
    standardGuide.clear();
    const readingGuide = isStandardGuidanceRoot(protocol?.protocol_id);
    for (const id of ["sequenceZoomOut", "sequenceZoomReset", "sequenceZoomIn"])
      byId(id).disabled = readingGuide;
    if (readingGuide) {
      void standardGuide.show(protocol.protocol_id);
      return;
    }
    if (!protocol) {
      byId("sequenceCanvas").innerHTML =
        '<div class="settings-empty">没有正式协议。</div>';
      return;
    }
    const pos = positions(protocol);
    const edges = (protocol.bindings || [])
      .map((edge) => {
        const a = pos[edge.from_node],
          b = pos[edge.to_node];
        if (!a || !b) return "";
        return `<line x1="${a.x + 230}" y1="${a.y + 46}" x2="${b.x}" y2="${b.y + 46}" marker-end="url(#sequenceArrow)"></line>`;
      })
      .join("");
    const nodes = (protocol.nodes || [])
      .map(
        (node) =>
          `<button class="sequenceReadNode" data-node="${escapeHtml(node.node_id)}" style="left:${pos[node.node_id].x}px;top:${pos[node.node_id].y}px"><strong>${escapeHtml(node.title || node.node_id)}</strong><span>${escapeHtml(node.node_type || "能力")}</span><small>${escapeHtml(node.description || node.instruction || "")}</small></button>`,
      )
      .join("");
    byId("sequenceCanvas").innerHTML =
      `<svg width="1200" height="900"><defs><marker id="sequenceArrow" markerWidth="9" markerHeight="9" refX="8" refY="3" orient="auto"><path d="M0,0 L0,6 L9,3 z"></path></marker></defs>${edges}</svg>${nodes}`;
    const doc = value.protocol_docs?.[protocol.protocol_id] || {};
    byId("sequenceDocument").innerHTML =
      `<h3>${escapeHtml(doc.title || protocol.protocol_name || protocol.protocol_id)}</h3><pre>${escapeHtml(doc.content || protocol.description || "没有协议文档。")}</pre>`;
    byId("sequenceCanvas")
      .querySelectorAll("[data-node]")
      .forEach(
        (button) =>
          (button.onclick = () => {
            const node = (protocol.nodes || []).find(
              (item) => item.node_id === button.dataset.node,
            );
            byId("sequenceDocument").innerHTML =
              `<h3>${escapeHtml(node.title || node.node_id)}</h3><pre>${escapeHtml(JSON.stringify(node, null, 2))}</pre>`;
          }),
      );
    apply();
  };
  byId("sequenceProtocolSelect").onchange = (event) => {
    selectedId = event.target.value;
    render();
  };
  byId("sequenceZoomOut").onclick = () => {
    zoom = Math.max(0.4, zoom - 0.1);
    apply();
  };
  byId("sequenceZoomIn").onclick = () => {
    zoom = Math.min(2.4, zoom + 0.1);
    apply();
  };
  byId("sequenceZoomReset").onclick = () => {
    zoom = 1;
    panX = 0;
    panY = 0;
    apply();
  };
  const viewport = byId("sequenceViewport");
  viewport.onpointerdown = (event) => {
    if (viewport.classList.contains("standardGuidanceViewport")) return;
    if (event.target.closest(".sequenceReadNode")) return;
    panning = {
      id: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      panX,
      panY,
    };
    viewport.setPointerCapture(event.pointerId);
  };
  viewport.onpointermove = (event) => {
    if (!panning || panning.id !== event.pointerId) return;
    panX = panning.panX + (event.clientX - panning.x) / zoom;
    panY = panning.panY + (event.clientY - panning.y) / zoom;
    apply();
  };
  viewport.onpointerup = () => {
    panning = null;
  };
  createRefreshController({ refresh: () => loadSequence() }).bind(app);
  render();
  mountV3PageFrame();
}
