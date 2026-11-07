async function loadSequence() {
  const guideQuery = new URLSearchParams(location.search);
  if (v3View === "sequence-canvas" && guideQuery.has("guide")) {
    return renderStandardGuidancePage(guideQuery.get("guide"), guideQuery.get("purpose"));
  }
  const scope = await sequencePackageReadyScope();
  const value = await api("/api/sequence");
  if (!sequencePackageScopeCurrent(scope)) return;
  if (v3View === "sequence-home") return renderSequenceHome(value);
  if (v3View === "sequence-details") return renderSequenceDetails(value);
  return renderSequenceCanvas(value);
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
    throw new Error("最近实际调用仅可在易辰桌面身份桥中读取");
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

async function renderSequenceHome(value) {
  const tools = sequenceTools(value),
    packages = sequencePackages(value),
    protocols = Array.isArray(value.protocols) ? value.protocols : [],
    rootPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE },
    nodePages = new Map(),
    expanded = new Set();
  let query = "",
    promptSource = "configuration";
  app.innerHTML = `<div class="pageShell"><header class="pageIntro"><div><h2>序轨协议概览</h2><p>查看工具树、序轨当前能力与真实提示词投影。</p></div>${refreshToolbarMarkup()}</header>
    <section class="standardGuidanceEntries" id="standardGuidanceEntrypoints" aria-label="标准运行指南"></section>
    <section class="surface"><header class="sectionHeader"><div><h3>工具树</h3><p>${packages.length} 个包节点 · ${tools.length} 项工具 · ${protocols.length} 项序轨能力</p></div><label class="field"><span>搜索</span><input id="sequenceSearch" type="search" placeholder="工具、能力或路径"></label></header><div class="sectionBody"><div id="sequenceToolTree" class="sequenceToolTree"></div><div id="sequenceHomePager"></div></div></section>
    <section class="surface"><header class="sectionHeader"><div><h3>工具提示词</h3><p id="sequencePromptMeta" class="muted"></p></div><label class="field"><span>来源</span><select id="sequencePromptSource"><option value="configuration">当前配置投影</option><option value="latest">最近实际调用</option></select></label></header><div class="sectionBody"><textarea id="sequencePrompt" class="settingsLargeText" readonly></textarea><div id="sequenceToken" class="summaryGrid"></div></div></section></div>`;
  void mountStandardGuidanceEntrypoints(byId("standardGuidanceEntrypoints"));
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
        : '<div class="emptyState">没有匹配项。</div>';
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
  const renderPrompt = async () => {
    byId("sequencePromptMeta").textContent = "正在读取...";
    try {
      const prompt = await sequencePromptProjection(promptSource);
      byId("sequencePrompt").value = String(prompt.content || "");
      byId("sequencePromptMeta").textContent =
        prompt.state === "available"
          ? `${promptSource === "latest" ? "实际调用" : "配置投影"} · ${prompt.created_at || "未记录"}`
          : `不可用 · ${prompt.reason_code || "未说明"}`;
      byId("sequenceToken").innerHTML =
        `<div class="summaryItem"><span>片段预估</span><strong>${escapeHtml(prompt.token_estimate ?? 0)}</strong></div><div class="summaryItem"><span>估算口径</span><strong>${escapeHtml(prompt.token_estimate_kind || "未报告")}</strong></div><div class="summaryItem"><span>包含工具 Schema</span><strong>${prompt.includes_tool_schemas ? "是" : "否"}</strong></div>`;
    } catch (error) {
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
  await renderPrompt();
  mountV3PageFrame();
}

function renderSequenceDetails(value) {
  const entries = sequenceDetailEntries(value),
    page = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  let query = "";
  app.innerHTML = `<div class="pageShell"><header class="pageIntro"><div><h2>工具与能力详情</h2><p>只读查看定义、权限、层级和已发布关联。</p></div>${refreshToolbarMarkup()}</header>
    <section class="surface"><header class="sectionHeader"><label class="field"><span>搜索</span><input id="sequenceDetailSearch" type="search"></label></header><div class="sectionBody"><div class="masterDetail"><aside class="masterPane"><div id="sequenceDetailList" class="masterList"></div><div id="sequenceDetailPager"></div></aside><section id="sequenceDetailBody" class="detailPane"><div class="emptyState">选择一项能力查看定义。</div></section></div></div></section></div>`;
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
        .join("") || '<div class="emptyState">没有匹配项。</div>';
    byId("sequenceDetailList")
      .querySelectorAll("[data-tool-index]")
      .forEach(
        (button) =>
          (button.onclick = () => {
            const entry = filtered[Number(button.dataset.toolIndex)], item = entry.item;
            byId("sequenceDetailBody").innerHTML =
              `<section class="settingsFormGroup"><header><h3>${escapeHtml(entry.name)}</h3><button id="sequenceExportPackage" ${item.state === "invalid" ? "disabled" : ""}>导出标准包</button></header><p id="sequencePackageStatus" role="status" aria-live="polite"></p><div class="v3DefinitionGrid">${Object.entries(
                item,
              )
                .map(
                  ([key, val]) =>
                    `<div><span>${escapeHtml(key)}</span><pre>${escapeHtml(typeof val === "string" ? val : JSON.stringify(val, null, 2))}</pre></div>`,
                )
                .join(
                  "",
                )}</div></section><section class="v3ReadonlyBlock"><strong>通过北辰对话导入</strong><span>将标准包作为对话附件交给北辰。已导入不等于已登记或可执行；登记、运行环境和权限仍需分别确认。</span></section>`;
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
  app.innerHTML = `<div class="pageShell sequenceReadPage"><header class="pageIntro"><div><h2>序轨协议画布</h2><p>正式协议只读浏览；人工构建与本地模拟已关闭。</p></div>${refreshToolbarMarkup()}</header>
    <div class="sequenceReadToolbar"><label>协议 <select id="sequenceProtocolSelect">${protocols.map((item) => `<option value="${escapeHtml(item.protocol_id)}">${escapeHtml(item.protocol_name || item.protocol_id)}</option>`).join("")}</select></label><button id="sequenceZoomOut" class="secondary iconButton" title="缩小">−</button><button id="sequenceZoomReset" class="secondary">100%</button><button id="sequenceZoomIn" class="secondary iconButton" title="放大">+</button><button disabled title="当前仅允许北辰中枢构建">新建协议</button><button disabled title="当前仅允许北辰中枢构建">管理接口</button></div>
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
        '<div class="emptyState">没有正式协议。</div>';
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
