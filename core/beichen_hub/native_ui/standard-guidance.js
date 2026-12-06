const standardGuidanceRootIds = Object.freeze([
  "beichen.sequence.authoring_guide",
  "beichen.hub.operating_guide",
  "yichen.framework.operating_guide",
]);

function isStandardGuidanceRoot(identifier) {
  return standardGuidanceRootIds.includes(identifier);
}

function createStandardGuidanceHttpPort(request = api) {
  return Object.freeze({
    catalog: () => request("/api/standard-guidance?operation=catalog"),
    read: (guideId, purpose = null) => {
      const query = new URLSearchParams({ operation: "read", guide_id: guideId });
      if (purpose !== null) query.set("purpose", purpose);
      return request("/api/standard-guidance?" + query.toString());
    },
  });
}

function requireStandardGuidanceReading(value, locator, purpose) {
  const keys = ["guide_id", "guide_name", "version", "definition_hash", "requested_locator", "locator_kind", "requested_purpose", "purpose", "resolution", "included_nodes", "content", "complete", "read_only"];
  if (!value || !isStandardGuidanceRoot(value.guide_id) ||
      Object.keys(value).length !== keys.length || keys.some((key) => !(key in value)) ||
      value.requested_locator !== locator || value.requested_purpose !== purpose ||
      typeof value.definition_hash !== "string" || !/^[0-9a-f]{64}$/.test(value.definition_hash) ||
      !["root", "guide_ref", "handbook_ref", "recovery_ref", "manual_ref"].includes(value.locator_kind) ||
      !["index", "known_purpose", "unknown_purpose_index"].includes(value.resolution) ||
      (value.resolution !== "known_purpose" && value.purpose !== "index") ||
      value.complete !== true || value.read_only !== true ||
      typeof value.content !== "string" || !value.content.trim() ||
      !Array.isArray(value.included_nodes) || !value.included_nodes.length ||
      new Set(value.included_nodes).size !== value.included_nodes.length ||
      new TextEncoder().encode(JSON.stringify(value)).byteLength > 24 * 1024) {
    throw new Error("guidance.response_invalid");
  }
  return value;
}

function standardGuidanceEntryMarkup(catalog) {
  if (catalog?.contract !== "yichen.standard-guidance.catalog.v1" ||
      catalog.navigation_kind !== "guide_navigation" || catalog.read_only !== true ||
      !Array.isArray(catalog.roots) || catalog.roots.length !== 3 ||
      catalog.roots.some((root, index) => root.guide_id !== standardGuidanceRootIds[index]) ||
      new TextEncoder().encode(JSON.stringify(catalog)).byteLength > 24 * 1024) {
    throw new Error("guidance.response_invalid");
  }
  return catalog.roots.map((root) => {
    const query = new URLSearchParams({ v3: "sequence-canvas", guide: root.guide_id });
    return `<a class="standardGuidanceEntry" href="/sequence?${escapeHtml(query.toString())}${escapeHtml(location.hash)}"><strong>${escapeHtml(root.guide_name)}</strong><span>${escapeHtml(root.description)}</span><small>只读指南 · ${escapeHtml(root.version)}</small></a>`;
  }).join("");
}

function standardGuidanceProtocolMarkup(protocol) {
  if (!isStandardGuidanceRoot(protocol.protocol_id)) throw new Error("guidance.response_invalid");
  const query = new URLSearchParams({ v3: "sequence-canvas", guide: protocol.protocol_id });
  return `<a class="sequenceCapabilityLeaf sequenceProtocolLeaf standardGuidanceProtocolEntry" href="/sequence?${escapeHtml(query.toString())}${escapeHtml(location.hash)}"><header><strong>${escapeHtml(protocol.protocol_name)}</strong><span class="statusPill">只读指南</span></header><div class="mini">${escapeHtml(protocol.protocol_id)}</div><p>${escapeHtml(protocol.description)}</p><footer><span>按目的选读</span></footer></a>`;
}

async function mountStandardGuidanceEntrypoints(host, port = createStandardGuidanceHttpPort(), isCurrent = () => true) {
  if (!host) return;
  host.innerHTML = '<div class="muted" role="status">正在读取指南入口</div>';
  try {
    const catalog = await port.catalog();
    if (!host.isConnected || !isCurrent()) return;
    host.innerHTML = standardGuidanceEntryMarkup(catalog);
  } catch (error) {
    if (!host.isConnected || !isCurrent()) return;
    host.textContent = standardGuidanceErrorMessage(error);
    host.setAttribute("role", "alert");
  }
}

function standardGuidanceErrorMessage(error) {
  const code = String(error?.message || error || "");
  if (code.includes("guidance_output_too_large") || code.includes("guidance.output_too_large"))
    return "完整阅读块超过 24 KiB，请选择更具体的目的。没有返回部分正文。";
  if (code.includes("guidance_locator_unknown") || code.includes("guidance.locator_unknown"))
    return "此引用尚无已确认的指南定位。";
  return "指南暂时无法读取。";
}

function createStandardGuidanceCanvasController({ canvas, documentHost, viewport, onSelectRoot, port = createStandardGuidanceHttpPort() }) {
  let revision = 0;
  let catalogPromise = null;
  let lastSelection = null;
  const layout = viewport.closest(".sequenceReadLayout");
  const clear = () => {
    revision += 1;
    layout?.classList.remove("standardGuidanceLayout");
    viewport.classList.remove("standardGuidanceViewport");
    canvas.classList.remove("standardGuidanceCanvas");
    documentHost.classList.remove("standardGuidanceDocument");
    delete canvas.dataset.navigationKind;
  };
  const show = async (locator, purpose = null) => {
    const generation = ++revision;
    lastSelection = { locator, purpose };
    layout?.classList.add("standardGuidanceLayout");
    viewport.classList.add("standardGuidanceViewport");
    canvas.classList.add("standardGuidanceCanvas");
    documentHost.classList.add("standardGuidanceDocument");
    canvas.dataset.navigationKind = "guide_navigation";
    canvas.innerHTML = '<div class="settings-empty" role="status">正在读取指南目录</div>';
    documentHost.innerHTML = '<div class="settings-empty" role="status">正在读取完整阅读块</div>';
    try {
      catalogPromise ||= port.catalog().catch((error) => { catalogPromise = null; throw error; });
      const [catalogResult, readResult] = await Promise.allSettled([catalogPromise, port.read(locator, purpose)]);
      if (generation !== revision || !canvas.isConnected || !documentHost.isConnected) return;
      if (catalogResult.status === "rejected") throw catalogResult.reason;
      const catalog = catalogResult.value;
      standardGuidanceEntryMarkup(catalog);
      const reading = readResult.status === "fulfilled" ? requireStandardGuidanceReading(readResult.value, locator, purpose) : null;
      const activeId = reading?.guide_id || locator;
      const root = catalog.roots.find((item) => item.guide_id === activeId);
      const selectedPurpose = reading?.purpose || purpose || "index";
      if (root && !Array.isArray(root.purposes)) throw new Error("guidance.response_invalid");
      canvas.innerHTML = `<nav class="standardGuidanceRoots" aria-label="标准指南">${catalog.roots.map((item) => `<button type="button" class="secondary" data-guide-root="${escapeHtml(item.guide_id)}" ${item.guide_id === activeId ? 'aria-current="page"' : ""}>${escapeHtml(item.guide_name)}</button>`).join("")}</nav>${root ? `<header class="standardGuidanceBranchHeader"><h3>${escapeHtml(root.guide_name)}</h3><span class="statusPill">只读导航</span></header><fieldset class="standardGuidancePurposes"><legend>完整阅读块</legend>${root.purposes.map((item) => `<label><input type="radio" name="standard-guidance-purpose" value="${escapeHtml(item.purpose)}" ${item.purpose === selectedPurpose ? "checked" : ""}><span>${escapeHtml(item.title)}</span></label>`).join("")}</fieldset>` : ""}`;
      canvas.querySelectorAll("[data-guide-root]").forEach((button) => {
        button.onclick = () => {
          onSelectRoot?.(button.dataset.guideRoot);
          show(button.dataset.guideRoot);
        };
      });
      canvas.querySelectorAll('input[name="standard-guidance-purpose"]').forEach((input) => {
        input.onchange = () => { if (input.checked) show(root.guide_id, input.value); };
      });
      if (readResult.status === "rejected") throw readResult.reason;
      if (!reading || !root) throw new Error("guidance.response_invalid");
      const title = document.createElement("h3");
      title.textContent = root.purposes.find((item) => item.purpose === reading.purpose)?.title || reading.guide_name;
      const meta = document.createElement("p");
      meta.className = "standardGuidanceReadMeta";
      meta.textContent = `${reading.guide_name} · ${reading.version} · 完整阅读块`;
      const body = document.createElement("pre");
      body.className = "standardGuidanceContent";
      body.textContent = reading.content;
      documentHost.replaceChildren(title, meta, body);
      documentHost.scrollTop = 0;
      if (reading.resolution === "unknown_purpose_index") {
        const notice = document.createElement("p");
        notice.setAttribute("role", "status");
        notice.textContent = "未识别所选目的，已返回完整短目录。";
        documentHost.insertBefore(notice, body);
      }
    } catch (error) {
      if (generation !== revision || !documentHost.isConnected) return;
      documentHost.innerHTML = `<div class="settings-empty" role="alert">${escapeHtml(standardGuidanceErrorMessage(error))}</div><button type="button" class="secondary" data-guide-retry>重试读取</button>`;
      documentHost.querySelector("[data-guide-retry]").onclick = () => show(lastSelection.locator, lastSelection.purpose);
    }
  };
  return Object.freeze({ show, clear, refresh: () => lastSelection ? show(lastSelection.locator, lastSelection.purpose) : Promise.resolve() });
}

function renderStandardGuidancePage(locator, purpose = null, port = createStandardGuidanceHttpPort()) {
  app.innerHTML = `<div class="pageShell sequenceReadPage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header><div class="sequenceReadLayout"><div id="standardGuideViewport" class="sequenceViewport"><div id="standardGuideCanvas" class="sequenceCanvas"></div></div><article id="standardGuideDocument" class="sequenceDocument" aria-label="指南阅读块" aria-live="polite"></article></div></div>`;
  const controller = createStandardGuidanceCanvasController({
    canvas: byId("standardGuideCanvas"),
    documentHost: byId("standardGuideDocument"),
    viewport: byId("standardGuideViewport"),
    port,
  });
  createRefreshController({ refresh: () => controller.refresh() }).bind(app);
  mountV3PageFrame();
  return controller.show(locator, purpose);
}
