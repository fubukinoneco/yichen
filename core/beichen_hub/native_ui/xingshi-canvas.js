async function loadXingshiV2() {
  if (v3View === "xingshi-canvas") return loadXingshiFormalCanvas();
  return loadXingshiOverview();
}

function renderXingshiDesktopHostRequired(title) {
  app.innerHTML = `<div class="pageShell"><section class="settings-group" aria-label="${escapeHtml(title)}"><div class="settings-group-body"><div class="xingshiDataUnavailable"><strong>需要易辰桌面</strong><div>请在已登录的易辰桌面中打开此页面。</div></div></div></section></div>`;
  mountV3PageFrame();
}

async function loadXingshiOverview() {
  return loadXingshiManualOverview();
}

async function loadXingshiFormalCanvas() {
  if (!embedded || window.parent === window)
    return renderXingshiDesktopHostRequired("认知流程图");
  const view = typeof captureSettingsView === "function" ? captureSettingsView() : null;
  const graph = await xingshiFormalHostRequest("graph_read", {});
  if (view && !view.isCurrent()) return;
  if (
    !graph ||
    !["available", "unavailable"].includes(graph.state) ||
    !Array.isArray(graph.nodes) ||
    !Array.isArray(graph.edges)
  )
    throw new Error("星识认知流程图读取合同无效");
  if (graph.state === "unavailable") {
    app.innerHTML = `<div class="pageShell"><header class="settings-page-actions">${refreshToolbarMarkup()}</header><section class="settings-group"><div class="settings-group-body"><div class="xingshiDataUnavailable"><strong>认知流程图当前不可用</strong><div>${escapeHtml(graph.reason || "未发布认知流程图")}</div></div></div></section></div>`;
    createRefreshController({ refresh: loadXingshiFormalCanvas }).bind(app);
    mountV3PageFrame();
    return;
  }
  const normalized = graph.nodes.map((node) => ({
    ...node,
    x: Number(node.position?.x) || 0,
    y: Number(node.position?.y) || 0,
    width: Math.max(160, Number(node.size?.width) || 220),
    height: Math.max(72, Number(node.size?.height) || 96),
  }));
  const minX = Math.min(0, ...normalized.map((node) => node.x)),
    minY = Math.min(0, ...normalized.map((node) => node.y));
  const shiftX = 40 - minX,
    shiftY = 40 - minY;
  normalized.forEach((node) => {
    node.x += shiftX;
    node.y += shiftY;
  });
  const nodeById = new Map(normalized.map((node) => [node.node_id, node]));
  const canvasWidth = Math.max(
    960,
    ...normalized.map((node) => node.x + node.width + 80),
  );
  const canvasHeight = Math.max(
    620,
    ...normalized.map((node) => node.y + node.height + 80),
  );
  const edges = graph.edges.filter(
    (edge) => nodeById.has(edge.from_node) && nodeById.has(edge.to_node),
  );
  const edgeMarkup = edges
    .map((edge) => {
      const from = nodeById.get(edge.from_node),
        to = nodeById.get(edge.to_node);
      const x1 = from.x + from.width,
        y1 = from.y + from.height / 2,
        x2 = to.x,
        y2 = to.y + to.height / 2;
      return `<g><line x1="${x1}" y1="${y1}" x2="${x2}" y2="${y2}" marker-end="url(#xingshiArrow)"></line>${edge.label ? `<text x="${(x1 + x2) / 2}" y="${(y1 + y2) / 2 - 6}">${escapeHtml(edge.label)}</text>` : ""}</g>`;
    })
    .join("");
  const nodeMarkup = normalized
    .map(
      (node) =>
        `<button class="xingshiFormalNode ${node.runtime_ready ? "ready" : ""}" style="left:${node.x}px;top:${node.y}px;width:${node.width}px;min-height:${node.height}px" data-node-id="${escapeHtml(node.node_id)}"><strong>${escapeHtml(node.title || node.node_id)}</strong><span>${escapeHtml(node.node_type || node.step_kind || "-")}</span><small>${escapeHtml(node.description || "")}</small></button>`,
    )
    .join("");
  app.innerHTML = `<div class="pageShell"><header class="settings-page-actions"><p class="settings-status">${escapeHtml(graph.title || graph.graph_id || "当前发布图")}</p>${refreshToolbarMarkup()}</header>
    <section class="settings-group"><header class="settings-group-head"><div class="summaryGrid"><div class="summaryItem"><span>发布时间</span><strong>${escapeHtml(graph.published_at || "-")}</strong></div><div class="summaryItem"><span>节点 / 连线</span><strong>${normalized.length} / ${edges.length}</strong></div><div class="summaryItem"><span>运行状态</span><strong>${graph.runtime_ready ? "就绪" : "未就绪"}</strong></div></div></header><div class="settings-group-body"><div class="sequenceReadToolbar"><button id="xingshiZoomOut" class="secondary iconButton settings-icon-button" title="缩小" aria-label="缩小">−</button><button id="xingshiZoomReset" class="secondary">100%</button><button id="xingshiZoomIn" class="secondary iconButton settings-icon-button" title="放大" aria-label="放大">+</button></div><div class="xingshiFormalLayout"><div id="xingshiFormalViewport" class="xingshiFormalViewport"><div id="xingshiFormalCanvas" class="xingshiFormalCanvas" style="width:${canvasWidth}px;height:${canvasHeight}px"><svg width="${canvasWidth}" height="${canvasHeight}" aria-hidden="true"><defs><marker id="xingshiArrow" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto"><path d="M0,0 L8,4 L0,8 Z"></path></marker></defs>${edgeMarkup}</svg>${nodeMarkup}</div></div><aside id="xingshiNodeDetail" class="sequenceDocument"><strong>节点详情</strong><p>选择节点查看执行信息。</p></aside></div></div></section></div>`;
  const viewport = byId("xingshiFormalViewport"),
    canvas = byId("xingshiFormalCanvas"),
    detail = byId("xingshiNodeDetail");
  let scale = 1,
    panX = 0,
    panY = 0,
    drag = null;
  const transform = () => {
    canvas.style.transform = `translate(${panX}px,${panY}px) scale(${scale})`;
    byId("xingshiZoomReset").textContent = Math.round(scale * 100) + "%";
  };
  const setScale = (next) => {
    scale = Math.min(1.8, Math.max(0.45, next));
    transform();
  };
  byId("xingshiZoomOut").onclick = () => setScale(scale - 0.1);
  byId("xingshiZoomIn").onclick = () => setScale(scale + 0.1);
  byId("xingshiZoomReset").onclick = () => {
    scale = 1;
    panX = 0;
    panY = 0;
    transform();
  };
  viewport.onpointerdown = (event) => {
    if (event.target.closest(".xingshiFormalNode")) return;
    drag = { x: event.clientX - panX, y: event.clientY - panY };
    viewport.setPointerCapture(event.pointerId);
  };
  viewport.onpointermove = (event) => {
    if (!drag) return;
    panX = event.clientX - drag.x;
    panY = event.clientY - drag.y;
    transform();
  };
  viewport.onpointerup = viewport.onpointercancel = () => {
    drag = null;
  };
  viewport.onwheel = (event) => {
    event.preventDefault();
    setScale(scale + (event.deltaY < 0 ? 0.08 : -0.08));
  };
  canvas.querySelectorAll(".xingshiFormalNode").forEach(
    (button) =>
      (button.onclick = () => {
        const node = nodeById.get(button.dataset.nodeId);
        if (!node) return;
        detail.innerHTML = `<strong>${escapeHtml(node.title || node.node_id)}</strong><dl><dt>节点 ID</dt><dd>${escapeHtml(node.node_id)}</dd><dt>类型</dt><dd>${escapeHtml(node.node_type || "-")}</dd><dt>步骤</dt><dd>${escapeHtml(node.step_kind || "-")}</dd><dt>执行器</dt><dd>${escapeHtml(node.executor || "-")}</dd><dt>操作</dt><dd>${escapeHtml(node.operation || "-")}</dd><dt>运行状态</dt><dd>${node.runtime_ready ? "就绪" : "未就绪"}</dd></dl><p>${escapeHtml(node.description || "")}</p>`;
      }),
  );
  createRefreshController({ refresh: loadXingshiFormalCanvas }).bind(app);
  mountV3PageFrame();
}
