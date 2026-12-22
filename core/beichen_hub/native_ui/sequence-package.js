let sequencePackageFrameScope = null;
let sequencePackageFrameRetired = false;
const sequencePackageScope = () => JSON.stringify(xingshiFormalDisplayScope);
window.addEventListener("xingshi-formal-display-scope", () => {
  if (sequencePackageFrameScope !== null && sequencePackageFrameScope !== sequencePackageScope()) {
    sequencePackageFrameRetired = true;
    if (typeof v3View !== "undefined" && v3View.startsWith("sequence-")) {
      app.innerHTML = '<div class="emptyState">工作区已切换，请重新打开“工具与技能（序轨协议）”。</div>';
      return;
    }
    const detail = byId("sequenceDetailBody"), list = byId("sequenceDetailList");
    if (list) list.innerHTML = "";
    if (detail) detail.innerHTML = '<div class="emptyState">工作区已切换，请重新打开“工具与技能（序轨协议）”。</div>';
  }
});

async function sequencePackageReadyScope() {
  if (embedded && window.parent !== window) {
    await xingshiFormalWaitForReady();
    if (!xingshiFormalDisplayScope) throw new Error("当前工作区尚未就绪");
  }
  if (sequencePackageFrameRetired) throw new Error("工作区已切换，请重新打开“工具与技能（序轨协议）”");
  const scope = sequencePackageScope();
  if (sequencePackageFrameScope === null) sequencePackageFrameScope = scope;
  return scope;
}

const sequencePackageScopeCurrent = (scope) => !sequencePackageFrameRetired && scope === sequencePackageScope();

const sameSequenceIdentity = (left, right) => Boolean(left && right && left.origin === right.origin && left.ref_id === right.ref_id && left.version === right.version);
const sequenceSelectionQuery = (identity, extra = {}) => new URLSearchParams({
  origin: identity.origin, ref_id: identity.ref_id, version: identity.version ?? "", ...extra,
});

let sequenceSkillGraphSerial = 0;

function sequenceSkillGraphMarkup(graph) {
  if (graph?.status !== "available") {
    return `<div class="settings-empty">${graph?.status === "unavailable" ? "此技能包的流程图当前无法使用" : "此技能包未附流程图"}</div>`;
  }
  const nodes = graph.nodes || [], edges = graph.edges || [];
  if (!nodes.length) return '<div class="settings-empty">流程图中没有节点</div>';
  const byId = new Map(nodes.map(node => [node.id, node]));
  const links = edges.filter(edge => byId.has(edge.from) && byId.has(edge.to));
  const outgoing = new Map(nodes.map(node => [node.id, []]));
  const indegree = new Map(nodes.map(node => [node.id, 0]));
  const levels = new Map(nodes.map(node => [node.id, 0]));
  for (const edge of links) {
    outgoing.get(edge.from).push(edge.to);
    indegree.set(edge.to, indegree.get(edge.to) + 1);
  }
  const ready = nodes.filter(node => indegree.get(node.id) === 0).map(node => node.id);
  for (let cursor = 0; cursor < ready.length; cursor += 1) {
    const from = ready[cursor];
    for (const to of outgoing.get(from)) {
      levels.set(to, Math.max(levels.get(to), levels.get(from) + 1));
      indegree.set(to, indegree.get(to) - 1);
      if (indegree.get(to) === 0) ready.push(to);
    }
  }
  // Keep cycle members visible even when there is no topological order.
  const processed = new Set(ready);
  const cycleLevel = Math.max(...levels.values()) + 1;
  const columns = new Map();
  const positions = new Map();
  for (const [index, node] of nodes.entries()) {
    const level = !links.length ? index % Math.min(4, Math.ceil(Math.sqrt(nodes.length)))
      : processed.has(node.id) ? levels.get(node.id) : cycleLevel;
    const row = columns.get(level) || 0;
    columns.set(level, row + 1);
    positions.set(node.id, { x: 42 + level * 252, y: 44 + row * 118 });
  }
  const width = Math.max(...[...positions.values()].map(point => point.x + 246));
  const height = Math.max(...[...positions.values()].map(point => point.y + 118));
  const arrow = `sequenceSkillArrow-${++sequenceSkillGraphSerial}`;
  const wires = links.map(edge => {
    const a = positions.get(edge.from), b = positions.get(edge.to);
    const x = a.x + 184, y = a.y + 32, endY = b.y + 32;
    const middle = (x + b.x) / 2;
    const path = b.x > a.x ? `M${x} ${y} C${middle} ${y},${middle} ${endY},${b.x} ${endY}` :
      `M${x} ${y} H${x + 20} V${b.y - 17} H${b.x - 19} V${endY} H${b.x}`;
    const label = `${byId.get(edge.from).title} → ${byId.get(edge.to).title}${edge.label ? ` · ${edge.label}` : ""}`;
    return `<path d="${path}" marker-end="url(#${arrow})"><title>${escapeHtml(label)}</title></path>`;
  }).join("");
  return `<div class="sequenceSkillGraph"><div class="sequenceReadToolbar sequenceSkillGraphToolbar"><button type="button" class="secondary iconButton" aria-label="缩小" title="缩小" data-skill-zoom="out">−</button><button type="button" class="secondary" aria-label="适合窗口" title="适合窗口" data-skill-zoom="fit">100%</button><button type="button" class="secondary iconButton" aria-label="放大" title="放大" data-skill-zoom="in">+</button><span>${nodes.length} 个节点 · ${links.length} 条连线</span></div><div class="sequenceSkillGraphViewport" tabindex="0" role="region" aria-label="技能流程图画布"><div class="sequenceSkillGraphBoard" style="width:${width}px;height:${height}px"><svg aria-hidden="true" width="${width}" height="${height}"><defs><marker id="${arrow}" markerWidth="8" markerHeight="8" refX="8" refY="4" orient="auto"><path d="M0,0 L8,4 L0,8 Z"></path></marker></defs>${wires}</svg>${nodes.map((node, index) => {
    const point = positions.get(node.id);
    return `<button type="button" class="sequenceSkillGraphNode" style="left:${point.x}px;top:${point.y}px" data-skill-node="${index}" title="${escapeHtml(node.title)}" aria-pressed="false"><strong>${escapeHtml(node.title)}</strong><span>${escapeHtml(node.type)}</span></button>`;
  }).join("")}</div></div><div class="sequenceSkillGraphDetail" data-skill-node-detail hidden></div></div>`;
}

function mountSequenceSkillGraph(host, graph) {
  const viewport = host.querySelector(".sequenceSkillGraphViewport");
  if (!viewport) return;
  const board = viewport.firstElementChild, fitButton = host.querySelector('[data-skill-zoom="fit"]');
  const detail = host.querySelector("[data-skill-node-detail]");
  const nodeButtons = host.querySelectorAll("[data-skill-node]");
  const titles = new Map(graph.nodes.map(node => [node.id, node.title]));
  let scale = 1, x = 0, y = 0, drag = null;
  const draw = () => {
    board.style.transform = `translate(${x}px,${y}px) scale(${scale})`;
    fitButton.textContent = `${Math.round(scale * 100)}%`;
  };
  const zoom = (next, atX = viewport.clientWidth / 2, atY = viewport.clientHeight / 2) => {
    next = Math.min(2, Math.max(0.3, next));
    x = atX - (atX - x) * next / scale;
    y = atY - (atY - y) * next / scale;
    scale = next;
    draw();
  };
  const fit = () => {
    scale = Math.max(0.3, Math.min(1, viewport.clientWidth / board.offsetWidth, viewport.clientHeight / board.offsetHeight));
    x = Math.max(0, (viewport.clientWidth - board.offsetWidth * scale) / 2);
    y = Math.max(0, (viewport.clientHeight - board.offsetHeight * scale) / 2);
    draw();
  };
  for (const button of host.querySelectorAll("[data-skill-zoom]")) {
    button.onclick = () => button === fitButton ? fit() : zoom(scale * (button.dataset.skillZoom === "in" ? 1.2 : 1 / 1.2));
  }
  viewport.addEventListener("wheel", event => {
    event.preventDefault();
    const rect = viewport.getBoundingClientRect();
    zoom(scale * (event.deltaY < 0 ? 1.1 : 1 / 1.1), event.clientX - rect.left, event.clientY - rect.top);
  }, { passive: false });
  viewport.onpointerdown = event => {
    if (event.button !== 0 || !event.isPrimary || event.target.closest("button")) return;
    drag = { id: event.pointerId, x: event.clientX - x, y: event.clientY - y };
    viewport.setPointerCapture(event.pointerId);
  };
  viewport.onpointermove = event => {
    if (drag?.id !== event.pointerId) return;
    x = event.clientX - drag.x;
    y = event.clientY - drag.y;
    draw();
  };
  viewport.onlostpointercapture = () => { drag = null; };
  viewport.onkeydown = event => {
    if (event.target !== viewport) return;
    switch (event.key) {
      case "ArrowLeft": x += 36; break;
      case "ArrowRight": x -= 36; break;
      case "ArrowUp": y += 36; break;
      case "ArrowDown": y -= 36; break;
      case "Home": fit(); break;
      default: return;
    }
    event.preventDefault();
    draw();
  };
  for (const button of nodeButtons) button.onclick = () => {
    const node = graph.nodes[Number(button.dataset.skillNode)];
    for (const candidate of nodeButtons) candidate.setAttribute("aria-pressed", String(candidate === button));
    const links = graph.edges.filter(edge => edge.from === node.id || edge.to === node.id);
    detail.innerHTML = `<strong>${escapeHtml(node.title)}</strong><span>${escapeHtml(node.type)} · ${escapeHtml(node.id)}</span>${links.length ? `<ul>${links.map(edge => `<li>${escapeHtml(titles.get(edge.from))} → ${escapeHtml(titles.get(edge.to))}${edge.label ? ` · ${escapeHtml(edge.label)}` : ""}</li>`).join("")}</ul>` : ""}`;
    detail.hidden = false;
  };
  fit();
}

function mountSequenceSkillViews(host, detail, isCurrent) {
  const description = detail.description || {}, files = detail.files || [];
  let view = "description", pendingReveal = false;
  host.innerHTML = `<header class="sequenceSkillHeader"><div><h3>${escapeHtml(description.name || detail.identity.ref_id)}</h3><span class="sequenceResourceIdentity">${escapeHtml(description.publisher_version || detail.identity.version || "")}</span></div>${files.length ? '<button type="button" class="secondary" data-skill-download>下载技能包</button>' : ""}</header><div class="sequenceSkillViews" role="group" aria-label="技能详情视图"><button type="button" data-skill-view="description" class="secondary">描述</button><button type="button" data-skill-view="files" class="secondary">文件</button><button type="button" data-skill-view="graph" class="secondary">流程图</button></div><p class="sequenceSkillStatus" data-skill-status role="status"></p><div data-skill-body></div>`;
  const body = host.querySelector("[data-skill-body]"), status = host.querySelector("[data-skill-status]");
  const desktop = embedded && window.parent !== window;
  async function reveal(file, button) {
    if (!isCurrent() || pendingReveal) return;
    pendingReveal = true;
    for (const trigger of body.querySelectorAll("[data-skill-reveal]")) trigger.disabled = true;
    try {
      const scope = await sequencePackageReadyScope();
      if (!isCurrent() || !button.isConnected || !sequencePackageScopeCurrent(scope)) return;
      const result = await beichenSettingsHostRequest("sequence_skill_reveal", {
        identity: detail.identity, content_pin: detail.content_pin, ordinal: file.ordinal, sha256: file.sha256,
      });
      if (isCurrent() && sequencePackageScopeCurrent(scope)) status.textContent = result.opened ? "已在文件资源管理器定位" : "文件不可用";
    } catch (_) {
      if (isCurrent()) status.textContent = "文件或版本已变更，请刷新后重试。";
    } finally {
      pendingReveal = false;
      if (isCurrent()) for (const trigger of body.querySelectorAll("[data-skill-reveal]")) trigger.disabled = false;
    }
  }
  const draw = () => {
    for (const button of host.querySelectorAll("[data-skill-view]")) button.setAttribute("aria-pressed", String(button.dataset.skillView === view));
    if (view === "description") {
      body.innerHTML = `<p>${escapeHtml(description.description)}</p>${description.body ? `<pre class="sequenceSkillInstructions">${escapeHtml(description.body)}</pre>` : ""}`;
      return;
    }
    if (view === "graph") {
      body.innerHTML = sequenceSkillGraphMarkup(detail.graph);
      mountSequenceSkillGraph(body, detail.graph);
      return;
    }
    body.innerHTML = files.length ? `<ul class="sequenceSkillFileList">${files.map((file, index) => `<li><div><strong>${escapeHtml(file.path)}</strong><span>${Number(file.size)} B</span></div>${desktop ? `<button type="button" class="secondary iconButton settings-icon-button" title="在文件资源管理器定位" aria-label="定位 ${escapeHtml(file.path)}" data-skill-reveal="${index}"${pendingReveal ? " disabled" : ""}>↗</button>` : ""}</li>`).join("")}</ul>` : '<div class="settings-empty">没有受管文件</div>';
    for (const button of body.querySelectorAll("[data-skill-reveal]")) button.onclick = () => reveal(files[Number(button.dataset.skillReveal)], button);
  };
  for (const button of host.querySelectorAll("[data-skill-view]")) button.onclick = () => {
    if (!isCurrent()) return;
    view = button.dataset.skillView;
    draw();
  };
  const download = host.querySelector("[data-skill-download]");
  if (download) download.onclick = async () => {
    if (!isCurrent() || download.disabled) return;
    download.disabled = true;
    try {
      const scope = await sequencePackageReadyScope();
      const url = `/api/sequence/skill/package?${sequenceSelectionQuery(detail.identity, { content_pin: detail.content_pin })}`;
      const response = await fetch(url, { headers: accessToken ? { "X-Yichen-Embed-Token": accessToken } : {} });
      if (!response.ok) throw new Error("Package changed");
      const blob = await response.blob();
      if (!isCurrent() || !sequencePackageScopeCurrent(scope)) return;
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      const match = /filename="([a-z0-9-]+\.zip)"/.exec(response.headers.get("Content-Disposition") || "");
      link.download = match?.[1] || "skill.zip";
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 1000);
    } catch (_) {
      if (isCurrent()) status.textContent = "此技能包当前无法使用。";
    } finally {
      if (isCurrent()) download.disabled = false;
    }
  };
  draw();
}

function sequenceDetailEntries(value) {
  const entries = sequenceTools(value).map(item => ({ kind: "tool", id: item.capability_id, name: sequenceToolName(item), item }));
  for (const item of value.protocols || []) entries.push({ kind: "protocol", id: item.protocol_id, name: item.protocol_name || item.protocol_id, item });
  for (const item of value.interface_catalog?.interfaces || []) {
    if (item.kind !== "tool") entries.push({ kind: item.kind, id: item.ref_id, name: item.display_name || item.ref_id, item });
  }
  for (const item of value.package_candidates || []) entries.push({ kind: "candidate", id: item.candidate_id, name: item.protocol_name || item.protocol_id || item.candidate_id, item });
  return entries;
}

async function exportSequencePackage(entry, button, status) {
  let scope = null;
  const live = () => button.isConnected && status.isConnected && !sequencePackageFrameRetired && (scope === null || sequencePackageScopeCurrent(scope));
  button.disabled = true;
  status.textContent = "正在导出...";
  try {
    scope = await sequencePackageReadyScope();
    const result = await api("/api/sequence/packages/export", jsonBody({ kind: entry.kind, id: entry.id }));
    if (!live()) return;
    const response = await fetch(result.content_url, { headers: accessToken ? { "X-Yichen-Embed-Token": accessToken } : {} });
    if (!response.ok) throw new Error("导出文件暂不可用，请重新查看状态");
    const blob = await response.blob();
    if (!live()) return;
    const url = URL.createObjectURL(blob), link = document.createElement("a");
    try {
      link.href = url;
      link.download = result.filename;
      link.click();
    } finally {
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    }
    status.textContent = result.carried_materials_complete
      ? "已导出声明材料；运行环境与权限需在目标端另行确认。"
      : "已导出，但包内仍有缺失材料：" + (result.missing_materials || []).join("、") + (result.missing_materials_truncated ? "；完整列表见包清单。" : "");
  } catch (error) {
    if (live()) status.textContent = error.message || "导出失败，请重试";
  } finally {
    if (live()) button.disabled = false;
  }
}
