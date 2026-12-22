/* Icons: Lucide v1.22.0, ISC License, Copyright (c) 2026 Lucide Icons and Contributors.
 * Permission to use, copy, modify, and/or distribute this software for any
 * purpose with or without fee is hereby granted, provided that the above
 * copyright notice and this permission notice appear in all copies.
 * THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 * WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 * MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 * ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 * WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 * ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 * OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 * Feather-derived icons: MIT License, Copyright (c) 2013-present Cole Bemis.
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE. Icon nodes are copied from the workspace lucide-react package.
 */
const memeIconNodes = {
  plus: '<path d="M5 12h14"/><path d="M12 5v14"/>',
  upload: '<path d="M12 3v12"/><path d="m17 8-5-5-5 5"/><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/>',
  save: '<path d="M15.2 3a2 2 0 0 1 1.4.6l3.8 3.8a2 2 0 0 1 .6 1.4V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z"/><path d="M17 21v-7a1 1 0 0 0-1-1H8a1 1 0 0 0-1 1v7"/><path d="M7 3v4a1 1 0 0 0 1 1h7"/>',
  trash: '<path d="M10 11v6"/><path d="M14 11v6"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M3 6h18"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>',
  undo: '<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/>',
  refresh: '<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/>',
  close: '<path d="M18 6 6 18"/><path d="m6 6 12 12"/>',
  image: '<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>',
  search: '<path d="m21 21-4.34-4.34"/><circle cx="11" cy="11" r="8"/>',
  download: '<path d="M12 15V3"/><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/>',
};
const memeIcon = name => `<svg class="memeIcon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${memeIconNodes[name] || memeIconNodes.image}</svg>`;
const memeButton = (id, icon, label, extra = "") => `<button id="meme${id}" type="button" title="${escapeHtml(label)}" aria-label="${escapeHtml(label)}" ${extra}>${memeIcon(icon)}<span>${escapeHtml(label)}</span></button>`;
const memeSameIds = (left, right) => Array.isArray(left) && Array.isArray(right)
  && left.length === right.length && [...left].sort().every((id, index) => id === [...right].sort()[index]);
const memeDefaultProfile = Object.freeze({ prefix: "/表情", category: "分类", tags: "标签", id: "编号", separator: "；" });

function memeFilteredItems(snapshot, { trash = false, category = "*", tagIds = [], query = "" } = {}) {
  const needle = query.trim().normalize("NFKC").toLocaleLowerCase();
  const names = new Map([...snapshot.categories, ...snapshot.tags].map(row => [row.id, row.name]));
  return snapshot.items.filter(item => Boolean(item.deleted) === trash
    && (trash || category === "*" || item.category_id === category)
    && (trash || tagIds.every(id => item.tag_ids.includes(id)))
    && (!needle || [item.id, item.name, item.category || names.get(item.category_id), ...(item.tags || item.tag_ids.map(id => names.get(id)))]
      .join(" ").normalize("NFKC").toLocaleLowerCase().includes(needle)));
}

function memeValidateSnapshot(value) {
  if (!value || value.revision === undefined || value.revision === null
      || ![value.categories, value.tags, value.items].every(Array.isArray)
      || !value.command_profile || typeof value.command_profile !== "object")
    throw new Error("图库回读不完整，请刷新重试。");
  return value;
}

function memeVerifyMutation(snapshot, operation, payload, result) {
  if (!result || String(result.revision) !== String(snapshot.revision))
    throw new Error("目录在保存后发生变化，尚未确认本次保存。请刷新后核对。");
  const [kind, action] = operation.split(".");
  const rows = kind === "category" ? snapshot.categories : kind === "tag" ? snapshot.tags : snapshot.items;
  const ids = payload.ids || (payload.id ? [payload.id] : result.id ? [result.id] : []);
  const matches = (row, fields) => Object.entries(fields).every(([key, value]) =>
    key === "tag_ids" ? memeSameIds(row[key], value) : row[key] === value);
  let valid = false;
  if (kind === "command") valid = matches(snapshot.command_profile, payload.profile || {});
  else if (action === "create") valid = rows.some(row => row.id === result.id && matches(row, payload));
  else if (action === "delete" || action === "merge")
    valid = ids.length > 0 && ids.every(id => !rows.some(row => row.id === id))
      && (action !== "merge" || rows.some(row => row.id === payload.target_id));
  else if (["trash", "restore"].includes(action))
    valid = ids.length > 0 && ids.every(id => rows.some(row => row.id === id && Boolean(row.deleted) === (action === "trash")));
  else if (action === "update") {
    const fields = Object.fromEntries(Object.entries(payload).filter(([key]) => !["id", "ids"].includes(key)));
    valid = ids.length > 0 && ids.every(id => rows.some(row => row.id === id && matches(row, fields)));
  }
  if (!valid) throw new Error("已提交，但资料回读与本次修改不一致。请刷新后核对，勿重复提交。");
}

let activeMemeLibrary = null;
async function loadMemeLibraryV3() {
  activeMemeLibrary?.dispose();
  const ui = {
    tab: "items", category: "*", tagIds: [], query: "", page: 1, pageSize: 24,
    selected: new Set(), focused: null, dirty: false, busy: false, mutating: false, taxonomyId: null,
    importOpen: false, importFiles: [], importCategory: "", importSequence: 0, importUrls: new Map(),
    snapshot: null, urls: new Map(), flights: new Map(), controllers: new Set(), mediaGeneration: 0,
  };
  const isCurrent = () => activeMemeLibrary === ui && app.querySelector(".memePage") !== null;
  const clearMedia = () => {
    ui.mediaGeneration++;
    ui.controllers.forEach(controller => controller.abort());
    ui.controllers.clear();
    ui.urls.forEach(url => URL.revokeObjectURL(url));
    ui.urls.clear(); ui.flights.clear();
  };
  const hasImportDraft = () => ui.importFiles.some(row => row.status !== "confirmed");
  const hasDraft = () => ui.dirty || hasImportDraft() || ui.taxonomyDraft?.();
  const unregisterLeave = typeof registerSettingsHostLeaveGuard === "function"
    ? registerSettingsHostLeaveGuard(() => ui.mutating
      ? { kind: "block", message: "正在存档并核对图库修改。" }
      : hasDraft() ? { kind: "confirm", message: "图库仍有未保存的修改。" } : null)
    : () => {};
  const clearImportUrls = () => { ui.importUrls.forEach(url => URL.revokeObjectURL(url)); ui.importUrls.clear(); };
  const beforeUnload = event => { if (ui.dirty || ui.busy || hasImportDraft()) { event.preventDefault(); event.returnValue = ""; } };
  ui.dispose = () => { unregisterLeave(); clearMedia(); clearImportUrls(); ui.importDialog?.remove(); ui.taxonomyDialog?.remove(); ui.refreshController?.stop(); window.removeEventListener("beforeunload", beforeUnload); };
  activeMemeLibrary = ui;
  window.addEventListener("beforeunload", beforeUnload);
  const find = id => app.querySelector("#meme" + id);
  const tell = (text, kind = "") => {
    ui.lastNotice = { text, kind };
    const node = find("Notice");
    if (node) { node.textContent = text; node.className = "status memeNotice " + kind; }
    for (const dialog of [ui.importDialog, ui.taxonomyDialog]) {
      const status = dialog?.querySelector('[data-meme-dialog-notice]');
      if (status) { status.textContent = text; status.className = "status memeNotice " + kind; }
    }
  };
  const fail = (error, submitted = false) => tell((submitted ? "已提交但尚未确认：" : "操作未完成：")
    + (error.message || String(error)), "bad");
  const discardDraft = () => !ui.dirty || window.confirm("放弃尚未保存的修改？");
  const setBusy = (busy, mutating = false) => {
    ui.busy = busy;
    ui.mutating = mutating;
    const root = app.querySelector(".memePage");
    root?.setAttribute("aria-busy", String(busy));
    for (const dialog of [ui.importDialog, ui.taxonomyDialog]) dialog?.setAttribute("aria-busy", String(busy));
    if (busy) ui.disabled = [app, ui.importDialog, ui.taxonomyDialog].filter(Boolean).flatMap(host => [...host.querySelectorAll("button,input,select,textarea,summary")]).map(node => {
      const disabled = node.disabled; node.disabled = true; return [node, disabled];
    });
    else { (ui.disabled || []).forEach(([node, disabled]) => { if (node.isConnected) node.disabled = disabled; }); ui.disabled = []; }
    for (const host of [app, ui.importDialog, ui.taxonomyDialog].filter(Boolean))
      host.querySelectorAll("summary").forEach(node => { node.setAttribute("aria-disabled", String(busy)); });
  };
  const acceptSnapshot = value => {
    const snapshot = memeValidateSnapshot(value);
    if (String(ui.snapshot?.revision) !== String(snapshot.revision)) clearMedia();
    ui.snapshot = snapshot;
    if (ui.category !== "*" && !snapshot.categories.some(row => row.id === ui.category)) ui.category = "*";
    ui.tagIds = ui.tagIds.filter(id => snapshot.tags.some(row => row.id === id));
    ui.selected = new Set([...ui.selected].filter(id => snapshot.items.some(row => row.id === id)));
    if (!snapshot.items.some(row => row.id === ui.focused
        && (!["items", "trash"].includes(ui.tab) || Boolean(row.deleted) === (ui.tab === "trash")))) ui.focused = null;
    if (!snapshot.categories.some(row => row.id === ui.importCategory)) ui.importCategory = snapshot.categories[0]?.id || "";
  };
  const refresh = async () => {
    if (ui.busy || !discardDraft()) return;
    setBusy(true);
    try { acceptSnapshot(await api("/api/memes")); ui.dirty = false; ui.taxonomyId = null; setBusy(false); render(); tell("已读取最新图库。", "good"); }
    catch (error) { fail(error); }
    finally { setBusy(false); }
  };
  const mutation = async (operation, payload, message, after = () => {}) => {
    if (ui.busy) return false;
    setBusy(true, true); let submitted = false;
    try {
      const result = await api("/api/memes/mutate", jsonBody({ operation, ...payload, expected_revision: ui.snapshot.revision }));
      submitted = true;
      const confirmed = memeValidateSnapshot(await api("/api/memes"));
      memeVerifyMutation(confirmed, operation, payload, result);
      acceptSnapshot(confirmed); ui.dirty = false; after(result); setBusy(false); render(); tell(message, "good");
      return true;
    } catch (error) { fail(error, submitted); return false; }
    finally { setBusy(false); }
  };
  const categoryName = id => ui.snapshot.categories.find(row => row.id === id)?.name || "分类缺失";
  const tagName = id => ui.snapshot.tags.find(row => row.id === id)?.name || "标签缺失";
  const itemById = id => ui.snapshot.items.find(row => row.id === id);
  const filtered = () => memeFilteredItems(ui.snapshot, { ...ui, trash: ui.tab === "trash" });
  const visible = () => {
    const rows = filtered();
    ui.page = Math.max(1, Math.min(ui.page, Math.ceil(rows.length / ui.pageSize) || 1));
    return rows.slice((ui.page - 1) * ui.pageSize, ui.page * ui.pageSize);
  };
  const bytesLabel = value => value >= 1024 * 1024 ? (value / 1024 / 1024).toFixed(2) + " MiB" : Math.ceil((value || 0) / 1024) + " KiB";
  const metaLabel = value => value ? `${value.mime_type} · ${value.width} × ${value.height} · ${bytesLabel(value.size_bytes)}${value.frames > 1 ? ` · ${value.frames} 帧` : ""}` : "不可用";
  const itemStatus = item => item.deleted ? "已回收" : !item.enabled ? "已禁用"
    : !item.small ? "小版本不可用，默认不可发" : ui.snapshot.categories.find(row => row.id === item.category_id)?.enabled === false ? "分类已禁用" : "已启用";
  const options = (rows, selected, blank = "") => (blank ? `<option value="">${escapeHtml(blank)}</option>` : "")
    + rows.map(row => `<option value="${escapeHtml(row.id)}" ${row.id === selected ? "selected" : ""}>${escapeHtml(row.name)}${row.enabled === false ? "（已禁用）" : ""}</option>`).join("");
  const tagChecks = (prefix, selected, label = "标签", manage = false) => `<fieldset class="memeTagField" data-meme-tag-picker="${prefix}"><legend>${escapeHtml(label)}</legend><div class="memeTagSelected"></div><details class="memeTagDropdown"><summary>选择标签${selected.length ? `（${selected.length}）` : ""}</summary><div class="memeTagMenu"><input type="search" aria-label="搜索标签" placeholder="搜索标签" autocomplete="off"><div class="memeTagChoices">`
    + (ui.snapshot.tags.length ? ui.snapshot.tags.map(tag => `<div class="memeTagOption" data-tag-name="${escapeHtml(tag.name)}"><label><input type="checkbox" data-${prefix}-tag="${escapeHtml(tag.id)}" ${selected.includes(tag.id) ? "checked" : ""}><span>${escapeHtml(tag.name)}${tag.enabled === false ? "（已禁用）" : ""}</span></label>${manage ? `<button type="button" class="secondary memeIconButton" data-tag-edit="${escapeHtml(tag.id)}" title="修改标签 ${escapeHtml(tag.name)}" aria-label="修改标签 ${escapeHtml(tag.name)}">${memeIcon("save")}</button>` : ""}</div>`).join("") : '<span class="muted">暂无标签</span>')
    + `</div><div class="memeTagNoMatch" hidden>没有匹配的标签</div>${manage ? '<button type="button" class="secondary" data-tag-create>' + memeIcon("plus") + '<span>新建标签</span></button>' : ""}</div></details></fieldset>`;
  const checkedTags = (prefix, host = app) => [...host.querySelectorAll(`[data-${prefix}-tag]:checked`)].map(node => node.getAttribute(`data-${prefix}-tag`));
  function bindTagPicker(host, prefix, selected, changed, manageKey = null) {
    const picker = host.querySelector(`[data-meme-tag-picker="${prefix}"]`);
    if (!picker) return;
    const chips = picker.querySelector(".memeTagSelected"), dropdown = picker.querySelector("details"), search = picker.querySelector('input[type="search"]');
    const sync = () => {
      chips.innerHTML = selected.map(id => `<button type="button" class="secondary memeTagChip" data-tag-remove="${escapeHtml(id)}" aria-label="移除标签 ${escapeHtml(tagName(id))}"><span>${escapeHtml(tagName(id))}</span>${memeIcon("close")}</button>`).join("");
      dropdown.querySelector("summary").textContent = `选择标签${selected.length ? `（${selected.length}）` : ""}`;
      chips.querySelectorAll("[data-tag-remove]").forEach(button => { button.onclick = () => {
        if (ui.busy) return;
        selected = selected.filter(id => id !== button.dataset.tagRemove);
        picker.querySelectorAll('input[type="checkbox"]').forEach(input => { input.checked = selected.includes(input.getAttribute(`data-${prefix}-tag`)); });
        sync(); changed([...selected]);
      }; });
    };
    picker.querySelectorAll('input[type="checkbox"]').forEach(input => { input.onchange = () => {
      if (ui.busy) return; selected = checkedTags(prefix, picker); sync(); changed([...selected]);
    }; });
    search.oninput = () => {
      const query = search.value.normalize("NFKC").toLocaleLowerCase().trim();
      const rows = [...picker.querySelectorAll(".memeTagOption")];
      rows.forEach(row => { row.hidden = !row.dataset.tagName.normalize("NFKC").toLocaleLowerCase().includes(query); });
      picker.querySelector(".memeTagNoMatch").hidden = !rows.length || rows.some(row => !row.hidden);
    };
    dropdown.ontoggle = () => { if (dropdown.open && !ui.busy) search.focus(); };
    dropdown.querySelector("summary").onclick = event => { if (ui.busy) event.preventDefault(); };
    dropdown.onkeydown = event => { if (event.key === "Escape" && dropdown.open) { event.preventDefault(); event.stopPropagation(); dropdown.open = false; dropdown.querySelector("summary").focus(); } };
    picker.querySelector("[data-tag-create]")?.addEventListener("click", () => openImportTaxonomy("tag", null, manageKey));
    picker.querySelectorAll("[data-tag-edit]").forEach(button => { button.onclick = () => openImportTaxonomy("tag", button.dataset.tagEdit, manageKey); });
    sync();
  }

  const imageUrl = async (id, variant) => {
    const key = `${ui.snapshot.revision}:${id}:${variant}`, generation = ui.mediaGeneration;
    if (ui.urls.has(key)) return ui.urls.get(key);
    if (ui.flights.has(key)) return ui.flights.get(key);
    const controller = new AbortController(); ui.controllers.add(controller);
    const request = (async () => {
      const headers = {}; if (accessToken) headers["X-Yichen-Embed-Token"] = accessToken;
      const response = await fetch("/api/memes/image?" + new URLSearchParams({ id, variant }), {
        headers, signal: controller.signal, credentials: "same-origin", cache: "no-store",
      });
      if (!response.ok) {
        const data = await response.json(); throw new Error(data.message || data.error || "图片读取失败");
      }
      const blob = await response.blob();
      if (!["image/png", "image/jpeg", "image/webp", "image/gif"].includes(blob.type)) throw new Error("图片格式不受支持。");
      if (generation !== ui.mediaGeneration || !isCurrent()) throw new Error("图片请求已失效。");
      const url = URL.createObjectURL(blob); ui.urls.set(key, url); return url;
    })();
    ui.flights.set(key, request);
    try { return await request; }
    finally { ui.controllers.delete(controller); if (ui.flights.get(key) === request) ui.flights.delete(key); }
  };
  const hydrateImages = async host => {
    const nodes = [...host.querySelectorAll("img[data-meme-image]")];
    let cursor = 0;
    await Promise.all(Array.from({ length: Math.min(4, nodes.length) }, async () => {
      while (cursor < nodes.length) {
        const image = nodes[cursor++]; if (!image.isConnected || !isCurrent()) continue;
        try {
          const url = await imageUrl(image.dataset.memeImage, image.dataset.variant || "small");
          if (image.isConnected && isCurrent()) {
            image.onerror = () => { image.hidden = true; const fallback = image.parentElement.querySelector(".memeImageFallback"); if (fallback) { fallback.hidden = false; fallback.textContent = "图片无法解码"; } };
            image.src = url; image.hidden = false; image.parentElement.querySelector(".memeImageFallback")?.setAttribute("hidden", "");
          }
        } catch (error) {
          if (image.isConnected && isCurrent()) { image.hidden = true; const fallback = image.parentElement.querySelector(".memeImageFallback"); if (fallback) { fallback.hidden = false; fallback.textContent = "预览不可用"; fallback.title = error.message; } }
        }
      }
    }));
    const live = new Set([...app.querySelectorAll("img[data-meme-image]")].map(node => `${ui.snapshot.revision}:${node.dataset.memeImage}:${node.dataset.variant || "small"}`));
    for (const [key, url] of ui.urls) if (ui.urls.size > 40 && !live.has(key)) { URL.revokeObjectURL(url); ui.urls.delete(key); }
  };
  const imageMarkup = (item, variant = "small") => `<span class="memeImageFallback">${memeIcon("image")}<span>${item[variant] ? "载入预览" : "小版本不可用"}</span></span>`
    + (item[variant] ? `<img data-meme-image="${escapeHtml(item.id)}" data-variant="${variant}" alt="${escapeHtml(item.name)}" hidden>` : "");
  const confirmImpact = (title, names, action, permanent = false) => new Promise(resolve => {
    const dialog = document.createElement("dialog"); dialog.className = "memeDialog settings-dialog";
    dialog.innerHTML = `<form method="dialog"><header><h3>${escapeHtml(title)}</h3><button value="cancel" formnovalidate class="memeIconButton secondary" aria-label="取消" title="取消">${memeIcon("close")}</button></header><p>涉及 ${names.length} 项</p><ul>${names.map(name => `<li>${escapeHtml(name)}</li>`).join("")}</ul>`
      + (permanent ? '<label class="memeConfirmCheck"><input type="checkbox" required>确认永久删除原图与小版本，此操作不可恢复</label>' : "")
      + `<footer><button value="cancel" formnovalidate class="secondary">取消</button><button value="confirm" class="${permanent ? "danger" : ""}">${escapeHtml(action)}</button></footer></form>`;
    dialog.addEventListener("close", () => { const accepted = dialog.returnValue === "confirm"; dialog.remove(); resolve(accepted); }, { once: true });
    app.append(dialog); dialog.showModal();
  });

  function bindTabs(host = app) {
    host.querySelectorAll("[data-meme-tab]").forEach(button => { button.onclick = () => {
      if (ui.busy || !discardDraft()) return;
      ui.tab = button.dataset.memeTab; ui.dirty = false; ui.taxonomyId = null;
      ui.selected.clear(); ui.focused = null; ui.page = 1;
      if (ui.tab === "trash" || ui.tab === "items") { ui.category = "*"; ui.tagIds = []; ui.query = ""; }
      render();
    }; });
    host.querySelectorAll('[role="tab"]').forEach(button => { button.onkeydown = event => {
      const tabs = [...app.querySelectorAll('.memeTabs [role="tab"]')], index = tabs.indexOf(button);
      const next = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1
        : event.key === "ArrowRight" ? (index + 1) % tabs.length
          : event.key === "ArrowLeft" ? (index - 1 + tabs.length) % tabs.length : -1;
      if (next < 0) return; event.preventDefault(); const key = tabs[next].dataset.memeTab;
      tabs[next].click(); app.querySelector(`.memeTabs [data-meme-tab="${key}"]`)?.focus();
    }; });
  }
  function render() {
    const count = ui.snapshot.items.filter(item => !item.deleted).length;
    const recycled = ui.snapshot.items.filter(item => item.deleted).length;
    app.innerHTML = `<div class="pageShell memePage"><header class="settings-page-actions memeCollectionTools"><div><p>${count} 张图片 · ${ui.snapshot.categories.length} 个分类 · ${ui.snapshot.tags.length} 个标签</p></div><div class="memeHeaderActions"><span class="memeRevision">revision ${escapeHtml(ui.snapshot.revision)}</span>${memeButton("Export", "download", "导出图库", 'class="secondary"')}${refreshToolbarMarkup()}</div></header>
      <div class="memeTabs" role="tablist" aria-label="北辰中枢（AI）表情库">${[["items", "图片库"], ["tags", "标签库"], ["categories", "分类管理"], ["commands", "指令设置"], ["trash", `回收站（${recycled}）`]].map(([key, label]) => `<button id="memeTab-${key}" type="button" role="tab" aria-selected="${ui.tab === key}" tabindex="${ui.tab === key ? 0 : -1}" data-meme-tab="${key}" aria-controls="memeBody">${escapeHtml(label)}</button>`).join("")}</div>
      <div id="memeNotice" class="status memeNotice" role="status" aria-live="polite"></div><div id="memeBody" role="tabpanel" aria-labelledby="memeTab-${ui.tab}"></div></div>`;
    ui.refreshController = createRefreshController({ refresh, hasDraft: () => ui.dirty || ui.busy || hasImportDraft() });
    ui.refreshController.bind(app.querySelector(".v3RefreshToolbar"));
    find("Export").onclick = async () => {
      if (ui.busy) return;
      setBusy(true);
      try {
        const headers = {}; if (accessToken) headers["X-Yichen-Embed-Token"] = accessToken;
        const response = await fetch("/api/memes/export", { headers, credentials: "same-origin", cache: "no-store" });
        if (!response.ok) { const error = await response.json(); throw new Error(error.message || error.error); }
        const blob = await response.blob(), url = URL.createObjectURL(blob), link = document.createElement("a");
        link.href = url; link.download = "beichen-meme-library.zip"; link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000); tell("图库快照已导出。", "good");
      } catch (error) { fail(error); }
      finally { setBusy(false); }
    };
    if (ui.tab === "items" || ui.tab === "trash") renderLibrary();
    else if (ui.tab === "commands") renderCommands();
    else renderTaxonomy();
    bindTabs(); mountV3PageFrame();
    if (ui.importDialog?.open) renderImport();
  }
  function renderLibrary() {
    const trash = ui.tab === "trash";
    find("Body").innerHTML = `<div class="memeWorkspace${trash ? " memeWorkspace--trash" : ""}">${trash ? "" : `<aside class="memeFolders" aria-label="分类"><header><h3>分类</h3>${memeButton("AddCategory", "plus", "新建分类", 'class="secondary memeIconButton"')}</header><div id="memeFolders"></div></aside>`}<section id="memeCollection" class="memeCollection" aria-label="${trash ? "回收站" : "图片库"}"></section><aside id="memeInspector" class="memeInspector" aria-label="图片详情"></aside></div>`;
    if (!trash) find("AddCategory").onclick = () => { if (!discardDraft()) return; ui.dirty = false; ui.tab = "categories"; ui.taxonomyId = null; render(); find("TaxonomyName").focus(); };
    renderFolders(); renderCollection(); renderInspector();
  }
  function renderFolders() {
    if (!find("Folders")) return;
    const rows = ui.snapshot.items.filter(item => Boolean(item.deleted) === (ui.tab === "trash"));
    find("Folders").innerHTML = [{ id: "*", name: "全部图片" }, ...ui.snapshot.categories].map(category => `<button type="button" data-meme-category="${escapeHtml(category.id)}" aria-pressed="${category.id === ui.category}"><span>${escapeHtml(category.name)}${category.enabled === false ? '<small>已禁用</small>' : ""}</span><span class="memeCount">${category.id === "*" ? rows.length : rows.filter(item => item.category_id === category.id).length}</span></button>`).join("");
    find("Folders").querySelectorAll("[data-meme-category]").forEach(button => { button.onclick = () => { ui.category = button.dataset.memeCategory; ui.page = 1; renderFolders(); renderCollection(); }; });
  }
  function renderCollection() {
    const rows = visible(), all = filtered(), trash = ui.tab === "trash";
    find("Collection").innerHTML = `<header class="memeCollectionTitle"><div><h3>${trash ? "回收站" : escapeHtml(ui.category === "*" ? "全部图片" : categoryName(ui.category))}</h3><span>${all.length} 张${ui.selected.size ? ` · 已选 ${ui.selected.size} 张` : ""}</span></div>${trash ? "" : memeButton("ImportToggle", "upload", "导入图片")}</header>
      <div class="memeSearch">${memeIcon("search")}<input id="memeSearch" type="search" value="${escapeHtml(ui.query)}" aria-label="搜索名称、编号、分类或标签" placeholder="搜索名称、编号、分类或标签"><button id="memeClearSearch" class="secondary memeIconButton" title="清除筛选" aria-label="清除筛选" type="button">${memeIcon("close")}</button></div>
      ${trash ? "" : `<div class="memeFilterTags">${tagChecks("filter", ui.tagIds, "标签筛选（同时满足）")}</div>`}
      <div class="memeSelectionBar"><label><input id="memeSelectPage" type="checkbox" ${rows.length && rows.every(item => ui.selected.has(item.id)) ? "checked" : ""} ${rows.length ? "" : "disabled"}>本页</label><span id="memeSelectedCount">已选 ${ui.selected.size} 张</span><button id="memeClearSelection" type="button" class="secondary" ${ui.selected.size ? "" : "disabled"}>清空选择</button></div>
      <div id="memeBatch" class="memeBatch" ${ui.selected.size ? "" : "hidden"}>${batchMarkup(trash)}</div>
      <div id="memeGrid" class="memeGrid">${rows.map(item => `<article class="memeCard ${item.id === ui.focused ? "isFocused" : ""}"><label class="memeCardSelect"><input type="checkbox" data-meme-select="${escapeHtml(item.id)}" aria-label="选择 ${escapeHtml(item.name)}" ${ui.selected.has(item.id) ? "checked" : ""}></label><button type="button" class="memeCardPreview" data-meme-focus="${escapeHtml(item.id)}" aria-pressed="${item.id === ui.focused}" title="查看 ${escapeHtml(item.name)}"><span class="memeThumbnail">${imageMarkup(item)}</span><strong>${escapeHtml(item.name)}</strong></button><span class="memeCardCategory">${escapeHtml(item.category || categoryName(item.category_id))}</span><span class="memeCardTags">${escapeHtml((item.tags || item.tag_ids.map(tagName)).join(" · ") || "无标签")}</span><span class="memeAvailability ${!item.small ? "warn" : item.deleted || !item.enabled ? "muted" : ""}">${escapeHtml(itemStatus(item))}</span></article>`).join("")}</div>
      ${rows.length ? "" : `<div class="memeEmpty">${memeIcon("image")}<h3>${all.length ? "本页没有图片" : ui.query || ui.tagIds.length ? "没有匹配的图片" : trash ? "回收站为空" : "暂无图片"}</h3></div>`}
      <div class="memePager"><button id="memePrevious" class="secondary" type="button" ${ui.page > 1 ? "" : "disabled"}>上一页</button><span>${ui.page} / ${Math.max(1, Math.ceil(all.length / ui.pageSize))}</span><button id="memeNext" class="secondary" type="button" ${ui.page * ui.pageSize < all.length ? "" : "disabled"}>下一页</button><label>每页<select id="memePageSize" aria-label="每页图片数">${[12, 24, 48].map(size => `<option ${size === ui.pageSize ? "selected" : ""}>${size}</option>`).join("")}</select></label></div>`;
    const search = find("Search"); let timer;
    search.oninput = () => { clearTimeout(timer); timer = setTimeout(() => { if (!search.isConnected || ui.busy) return; ui.query = search.value; ui.page = 1; renderCollection(); find("Search").focus(); }, 180); };
    find("ClearSearch").onclick = () => { ui.query = ""; ui.tagIds = []; ui.page = 1; renderCollection(); find("Search").focus(); };
    if (!trash) bindTagPicker(find("Collection"), "filter", ui.tagIds, ids => { ui.tagIds = ids; ui.page = 1; renderCollection(); });
    find("ImportToggle")?.addEventListener("click", openImport);
    find("SelectPage").onchange = event => { rows.forEach(item => event.target.checked ? ui.selected.add(item.id) : ui.selected.delete(item.id)); renderCollection(); };
    find("ClearSelection").onclick = () => { ui.selected.clear(); renderCollection(); };
    find("Collection").querySelectorAll("[data-meme-select]").forEach(input => { input.onchange = () => { input.checked ? ui.selected.add(input.dataset.memeSelect) : ui.selected.delete(input.dataset.memeSelect); renderCollection(); }; });
    find("Collection").querySelectorAll("[data-meme-focus]").forEach(button => { button.onclick = () => {
      if (!discardDraft()) return; ui.dirty = false; ui.focused = button.dataset.memeFocus; renderCollection(); renderInspector();
      if (window.matchMedia("(max-width: 900px)").matches) find("Inspector").scrollIntoView({ block: "start" });
    }; });
    find("Previous").onclick = () => { ui.page--; renderCollection(); };
    find("Next").onclick = () => { ui.page++; renderCollection(); };
    find("PageSize").onchange = event => { ui.pageSize = Number(event.target.value); ui.page = 1; renderCollection(); };
    bindBatch(); bindTabs(find("Collection")); void hydrateImages(find("Grid"));
  }
  function importMarkup() {
    const pending = ui.importFiles.filter(row => row.status !== "confirmed");
    return `<header><div><h3 id="memeImportTitle">导入图片</h3><p>PNG / JPEG / WebP / GIF · 每张最多 10 MiB</p></div>${memeButton("ImportClose", "close", "关闭导入", 'class="secondary memeIconButton"')}</header><div data-meme-dialog-notice class="status memeNotice" role="status"></div><section class="memeImport"><label for="memeImportCategory">统一目标分类</label><div class="memeImportCategoryRow"><select id="memeImportCategory">${options(ui.snapshot.categories, ui.importCategory, "选择分类")}</select>${memeButton("ImportCategoryCreate", "plus", "新建分类", 'class="secondary"')}${memeButton("ImportCategoryEdit", "save", "修改分类", 'class="secondary"' + (ui.importCategory ? "" : " disabled"))}</div><label class="memeFileLabel" for="memeImportFiles">图片文件</label><input id="memeImportFiles" type="file" multiple accept="image/png,image/jpeg,image/webp,image/gif,.png,.jpg,.jpeg,.webp,.gif"><ul class="memeImportFiles">${ui.importFiles.map(row => `<li data-import-file="${row.key}" class="memeImportFile ${row.status === "confirmed" ? "isConfirmed" : ""}"><div class="memeImportPreview">${memeIcon("image")}<img data-import-preview="${row.key}" alt="${escapeHtml(row.file.name)}" loading="lazy" hidden></div><div class="memeImportFileBody"><header><div><strong>${escapeHtml(row.file.name)}</strong><small>${bytesLabel(row.file.size)}</small></div><button type="button" class="secondary memeIconButton" data-import-remove="${row.key}" aria-label="移除 ${escapeHtml(row.file.name)}" title="移除图片">${memeIcon("close")}</button></header>${row.status === "confirmed" || row.status === "submitted" ? `<p class="memeImportFileStatus">${escapeHtml(row.message || "已提交，等待回读核对")}</p><div class="memeReadonlyTags">${escapeHtml(row.tagIds.map(tagName).join(" · ") || "无标签")}</div>` : tagChecks("import-" + row.key, row.tagIds, "此图标签", true)}${row.status === "failed" ? `<p class="memeImportFileStatus bad">${escapeHtml(row.message)}</p>` : ""}</div></li>`).join("")}</ul>${ui.importFiles.length ? "" : '<div class="memeImportEmpty">尚未选择图片</div>'}</section><footer><span>${pending.length} 张待确认 · ${ui.importFiles.length - pending.length} 张已存档</span><div class="memeFormActions">${memeButton("ImportClear", "trash", "清空列表", 'class="secondary"' + (ui.importFiles.length ? "" : " disabled"))}${memeButton("ImportCancel", "close", "取消", 'class="secondary"')}${memeButton("ImportSubmit", "upload", pending.some(row => row.status === "submitted") ? "核对并继续导入" : "存档图片", pending.length && ui.importCategory ? "" : "disabled")}</div></footer>`;
  }
  const importFind = id => ui.importDialog?.querySelector("#meme" + id);
  function openImport() {
    const hadDraft = ui.dirty;
    if (ui.busy || !discardDraft()) return;
    ui.dirty = false;
    if (hadDraft) renderInspector();
    if (ui.importDialog?.open) return;
    const dialog = document.createElement("dialog");
    dialog.className = "memeDialog memeImportDialog memePage settings-dialog";
    dialog.setAttribute("aria-labelledby", "memeImportTitle");
    ui.importDialog = dialog; ui.importOpen = true;
    const close = () => { if (!ui.busy) dialog.close(); };
    dialog.addEventListener("cancel", event => { event.preventDefault(); close(); });
    dialog.addEventListener("close", () => {
      clearImportUrls(); dialog.remove();
      if (ui.importDialog === dialog) { ui.importDialog = null; ui.importOpen = false; }
      find("ImportToggle")?.focus();
    }, { once: true });
    document.body.append(dialog); renderImport(); dialog.showModal(); importFind("ImportCategory").focus();
  }
  function renderImport() {
    if (!ui.importDialog) return;
    const focus = ui.importDialog.contains(document.activeElement) ? document.activeElement.id : "";
    ui.importDialog.innerHTML = importMarkup(); bindImport();
    if (ui.lastNotice) {
      const status = ui.importDialog.querySelector("[data-meme-dialog-notice]");
      status.textContent = ui.lastNotice.text; status.className = "status memeNotice " + ui.lastNotice.kind;
    }
    if (focus) ui.importDialog.querySelector("#" + focus)?.focus();
    void hydrateImportPreviews();
  }
  async function hydrateImportPreviews() {
    const host = ui.importDialog;
    for (const image of host.querySelectorAll("[data-import-preview]")) {
      const row = ui.importFiles.find(entry => String(entry.key) === image.dataset.importPreview);
      if (!row) continue;
      try {
        if (!ui.importUrls.has(row.key)) {
          if (!row.file.size || row.file.size > 10 * 1024 * 1024) throw new Error("图片超出预览字节范围");
          const header = globalThis.YichenAvatarCrop.imageHeader(await row.file.slice(0, 256 * 1024).arrayBuffer());
          if (!header.width || !header.height || header.width > 8192 || header.height > 8192 || header.width * header.height > 32_000_000)
            throw new Error("原图过大，未解码预览");
          if (!image.isConnected || ui.importDialog !== host || !ui.importFiles.includes(row)) continue;
          ui.importUrls.set(row.key, URL.createObjectURL(row.file));
        }
        if (!image.isConnected || ui.importDialog !== host) continue;
        image.onload = () => image.parentElement.querySelector("svg")?.setAttribute("hidden", "");
        image.onerror = () => { image.hidden = true; image.parentElement.querySelector("svg")?.removeAttribute("hidden"); };
        image.src = ui.importUrls.get(row.key); image.hidden = false;
      } catch (_) { image.hidden = true; }
    }
  }
  function openImportTaxonomy(kind, id = null, fileKey = null) {
    if (ui.busy || ui.taxonomyDialog?.open) return;
    const rows = kind === "category" ? ui.snapshot.categories : ui.snapshot.tags;
    const editing = rows.find(row => row.id === id), label = kind === "category" ? "分类" : "标签";
    const previous = document.activeElement, dialog = document.createElement("dialog");
    dialog.className = "memeDialog memePage settings-dialog"; dialog.setAttribute("aria-labelledby", "memeImportTaxonomyTitle");
    ui.taxonomyDialog = dialog;
    dialog.innerHTML = `<form><header><h3 id="memeImportTaxonomyTitle">${editing ? "修改" : "新建"}${label}</h3><button type="button" class="secondary memeIconButton" data-editor-close aria-label="关闭${label}编辑" title="关闭">${memeIcon("close")}</button></header><div data-meme-dialog-notice class="status memeNotice" role="status"></div><label for="memeImportTaxonomyName">名称</label><input id="memeImportTaxonomyName" required maxlength="32" value="${escapeHtml(editing?.name || "")}"><label class="memeEnabled"><input id="memeImportTaxonomyEnabled" type="checkbox" ${editing?.enabled !== false ? "checked" : ""}>启用</label><footer><button type="button" class="secondary" data-editor-close>取消</button><button type="submit" disabled>${memeIcon(editing ? "save" : "plus")}<span>${editing ? "保存修改" : "创建"}</span></button></footer></form>`;
    const form = dialog.querySelector("form"), name = dialog.querySelector("#memeImportTaxonomyName"), enabled = dialog.querySelector("#memeImportTaxonomyEnabled");
    const dirty = () => name.value !== (editing?.name || "") || enabled.checked !== (editing?.enabled !== false);
    ui.taxonomyDraft = () => dialog.open && dirty();
    const close = () => { if (!ui.busy && (!dirty() || window.confirm("放弃尚未保存的修改？"))) dialog.close(); };
    form.oninput = () => { form.querySelector('[type="submit"]').disabled = !name.value.trim() || !dirty(); };
    form.onsubmit = async event => {
      event.preventDefault(); if (ui.busy || !dirty()) return;
      const payload = { name: name.value.normalize("NFKC").trim(), enabled: enabled.checked, ...(editing ? { id: editing.id } : {}) };
      const saved = await mutation(kind + (editing ? ".update" : ".create"), payload, `${label}已${editing ? "修改" : "创建"}并回读确认。`, result => {
        if (!editing && kind === "category") ui.importCategory = result.id;
        if (!editing && kind === "tag") {
          const row = ui.importFiles.find(entry => entry.key === fileKey);
          if (row) row.tagIds = [...new Set([...row.tagIds, result.id])];
        }
      });
      if (saved) dialog.close();
    };
    dialog.querySelectorAll("[data-editor-close]").forEach(button => { button.onclick = close; });
    dialog.oncancel = event => { event.preventDefault(); close(); };
    dialog.addEventListener("close", () => {
      dialog.remove(); if (ui.taxonomyDialog === dialog) { ui.taxonomyDialog = null; ui.taxonomyDraft = null; }
      if (previous?.isConnected) previous.focus();
      else if (fileKey !== null) ui.importDialog?.querySelector(`[data-import-file="${fileKey}"] summary`)?.focus();
      else importFind("ImportCategory")?.focus();
    }, { once: true });
    document.body.append(dialog); dialog.showModal(); name.focus();
  }
  function bindImport() {
    const close = () => { if (!ui.busy) ui.importDialog.close(); };
    importFind("ImportClose").onclick = importFind("ImportCancel").onclick = close;
    importFind("ImportCategory").onchange = event => { ui.importCategory = event.target.value; importFind("ImportSubmit").disabled = !hasImportDraft() || !ui.importCategory; importFind("ImportCategoryEdit").disabled = !ui.importCategory; };
    importFind("ImportCategoryCreate").onclick = () => openImportTaxonomy("category");
    importFind("ImportCategoryEdit").onclick = () => openImportTaxonomy("category", ui.importCategory);
    const appendFiles = files => {
      if (ui.busy) return;
      ui.importFiles.push(...[...files].map(file => ({ key: ++ui.importSequence, file, tagIds: [], status: "pending", message: "" })));
      renderImport();
    };
    importFind("ImportFiles").onchange = event => appendFiles(event.target.files);
    ui.importDialog.querySelectorAll("[data-import-remove]").forEach(button => { button.onclick = () => {
      if (ui.busy) return;
      const key = Number(button.dataset.importRemove), url = ui.importUrls.get(key);
      if (url) URL.revokeObjectURL(url); ui.importUrls.delete(key);
      ui.importFiles = ui.importFiles.filter(row => row.key !== key); renderImport();
    }; });
    for (const row of ui.importFiles) if (!["confirmed", "submitted"].includes(row.status))
      bindTagPicker(ui.importDialog, "import-" + row.key, row.tagIds, ids => { row.tagIds = ids; }, row.key);
    importFind("ImportSubmit").onclick = importFiles;
    importFind("ImportClear").onclick = () => {
      if (ui.busy || (hasImportDraft() && !window.confirm("清空尚未导入的图片和标签草稿？"))) return;
      clearImportUrls(); ui.importFiles = []; renderImport();
    };
    const area = ui.importDialog.querySelector(".memeImport");
    area.ondragover = event => { if (event.dataTransfer?.types?.includes("Files")) event.preventDefault(); };
    area.ondrop = event => { event.preventDefault(); appendFiles(event.dataTransfer?.files || []); };
  }
  async function importFiles() {
    if (ui.busy || !ui.importCategory || !hasImportDraft()) return;
    const pending = ui.importFiles.filter(row => !["confirmed", "submitted"].includes(row.status));
    const invalid = pending.find(row => !row.file.size || row.file.size > 10 * 1024 * 1024);
    if (invalid) { tell(`${invalid.file.name}：文件为空或超过 10 MiB。本批未提交。`, "bad"); return; }
    const verify = snapshot => {
      for (const row of ui.importFiles.filter(entry => entry.status === "submitted")) {
        const stored = snapshot.items.find(item => item.id === row.receipt.id);
        if (!stored || stored.deleted || stored.name !== row.receipt.name || stored.category_id !== row.receipt.category_id || !memeSameIds(stored.tag_ids, row.receipt.tag_ids))
          throw new Error("已提交图片的回读不一致，请核对图库，勿重复导入。");
      }
    };
    const confirmRows = () => { for (const row of ui.importFiles) if (row.status === "submitted") { row.status = "confirmed"; row.message = row.deduplicated ? "已存在，保留图库原有资料" : "已存档并回读确认"; } };
    setBusy(true, true); let expected = ui.snapshot.revision, submitted = false, failure = null, count = 0;
    try {
      if (ui.importFiles.some(row => row.status === "submitted")) {
        const snapshot = memeValidateSnapshot(await api("/api/memes")); verify(snapshot); acceptSnapshot(snapshot);
        count += ui.importFiles.filter(row => row.status === "submitted").length; confirmRows(); expected = snapshot.revision;
      }
      for (const row of pending) {
      try {
        const data = await new Promise((resolve, reject) => {
          const reader = new FileReader(); reader.onerror = () => reject(new Error("图片读取失败。"));
          reader.onload = () => resolve(String(reader.result || "").split(",")[1] || ""); reader.readAsDataURL(row.file);
        });
        const result = await api("/api/memes/import", jsonBody({ name: row.file.name, category_id: ui.importCategory, tag_ids: [...row.tagIds], data_base64: data, expected_revision: expected }));
        submitted = true;
        if (!result.item?.id || result.revision === undefined) throw new Error("导入回执不完整，请刷新核对。");
        expected = result.revision; count++; row.status = "submitted"; row.receipt = result.item; row.deduplicated = result.deduplicated; row.message = "已提交，等待回读核对";
      } catch (error) { failure = error; row.status = "failed"; row.message = "未确认，已停止后续导入。" + (error.message || error); break; }
      }
      const confirmed = memeValidateSnapshot(await api("/api/memes"));
      if (String(confirmed.revision) !== String(expected))
        throw new Error("导入后的图库回读不一致，请刷新核对，勿重复导入。");
      verify(confirmed); confirmRows();
      acceptSnapshot(confirmed); ui.dirty = false;
      setBusy(false); render();
      if (failure) tell(`已回读确认 ${count} 张图片；后续导入已停止：${failure.message || failure}`, "bad");
      else tell(`已回读确认 ${count} 张图片。`, "good");
    } catch (error) { fail(error, submitted); }
    finally { setBusy(false); renderImport(); }
  }
  function batchMarkup(trash) {
    return `<label for="memeBatchAction">批量操作</label><select id="memeBatchAction">${(trash ? [["restore", "恢复"], ["delete", "永久删除"]] : [["move", "移动分类"], ["tags", "替换标签"], ["enable", "启用"], ["disable", "禁用"], ["trash", "放入回收站"]]).map(([key, label]) => `<option value="${key}">${label}</option>`).join("")}</select><select id="memeBatchCategory" aria-label="批量移动目标分类" ${trash ? "hidden" : ""}>${options(ui.snapshot.categories, ui.category === "*" ? "" : ui.category, "选择分类")}</select><div id="memeBatchTags" hidden>${tagChecks("batch", [])}</div><button id="memeBatchApply" type="button">应用到已选 ${ui.selected.size} 张</button>`;
  }
  function bindBatch() {
    if (!ui.selected.size) return;
    bindTagPicker(find("Batch"), "batch", [], () => {});
    find("BatchAction").onchange = event => { find("BatchCategory").hidden = event.target.value !== "move"; find("BatchTags").hidden = event.target.value !== "tags"; };
    find("BatchApply").onclick = async () => {
      if (!discardDraft()) return;
      const ids = [...ui.selected], rows = ids.map(itemById).filter(Boolean), action = find("BatchAction").value;
      let operation = "item.update", payload = { ids }, label;
      if (action === "move") { payload.category_id = find("BatchCategory").value; if (!payload.category_id) { tell("请选择目标分类。", "bad"); return; } label = "移动到“" + categoryName(payload.category_id) + "”"; }
      else if (action === "tags") { payload.tag_ids = checkedTags("batch"); label = "替换标签为“" + (payload.tag_ids.map(tagName).join("、") || "无标签") + "”"; }
      else if (action === "enable" || action === "disable") { payload.enabled = action === "enable"; label = payload.enabled ? "启用" : "禁用"; }
      else { operation = "item." + action; label = action === "delete" ? "永久删除" : action === "restore" ? "恢复" : "放入回收站"; if (action === "delete") payload.confirm = true; }
      if (!await confirmImpact(label, rows.map(item => `${item.name}（${item.id}）`), label, action === "delete")) return;
      await mutation(operation, payload, `${label}已回读确认。`, () => { ui.selected.clear(); });
    };
  }
  function renderInspector() {
    const item = itemById(ui.focused);
    const host = find("Inspector");
    if (!item) { host.innerHTML = `<header><h3>图片详情</h3></header><div class="memeEmpty">${memeIcon("image")}<p>未选择图片</p></div>`; return; }
    const trash = Boolean(item.deleted);
    host.innerHTML = `<header><h3>图片详情</h3><span id="memeDirty" class="memeDirty" hidden>未保存</span>${memeButton("CloseInspector", "close", "关闭详情", 'class="secondary memeIconButton"')}</header><div id="memeDetailPreview" class="memeDetailPreview">${imageMarkup(item)}</div><div class="memePreviewActions">${memeButton("Original", "image", "查看原图", 'class="secondary"')}<span id="memePreviewVariant">小版本预览</span></div><dl class="memeMetadata"><dt>编号</dt><dd>${escapeHtml(item.id)}</dd><dt>状态</dt><dd>${escapeHtml(itemStatus(item))}</dd><dt>原图</dt><dd>${escapeHtml(metaLabel(item.original))}</dd><dt>小版本</dt><dd>${escapeHtml(metaLabel(item.small))}</dd>${item.small_error ? `<dt>生成错误</dt><dd class="bad">${escapeHtml(item.small_error)}</dd>` : ""}</dl>
      <form id="memeItemForm">${trash ? `<dl class="memeMetadata memeTrashAttributes"><dt>图片名称</dt><dd>${escapeHtml(item.name)}</dd><dt>原分类</dt><dd>${escapeHtml(item.category || categoryName(item.category_id))}</dd><dt>原标签</dt><dd>${escapeHtml((item.tags || item.tag_ids.map(tagName)).join(" · ") || "无标签")}</dd><dt>原状态</dt><dd>${item.enabled === false ? "已禁用" : "启用"}</dd></dl>` : `<label for="memeItemName">图片名称</label><input id="memeItemName" value="${escapeHtml(item.name)}" required maxlength="80"><label for="memeItemCategory">分类</label><select id="memeItemCategory">${options(ui.snapshot.categories, item.category_id)}</select>${tagChecks("item", item.tag_ids)}<label class="memeEnabled"><input id="memeItemEnabled" type="checkbox" ${item.enabled !== false ? "checked" : ""}>启用</label>`}<div class="memeFormActions">${trash ? memeButton("RestoreItem", "undo", "恢复图片") + memeButton("DeleteItem", "trash", "永久删除", 'class="danger"') : '<button id="memeItemSave" type="submit" disabled>' + memeIcon("save") + '<span>保存</span></button>' + memeButton("ItemRevert", "undo", "放弃图片修改", 'class="secondary memeIconButton" disabled') + memeButton("TrashItem", "trash", "放入回收站", 'class="secondary memeIconButton"')}</div></form>`;
    find("CloseInspector").onclick = () => { if (!discardDraft()) return; ui.dirty = false; ui.focused = null; renderCollection(); renderInspector(); };
    find("Original").onclick = async () => {
      const button = find("Original"); button.disabled = true;
      try { const url = await imageUrl(item.id, "original"); if (item.id !== ui.focused || !isCurrent()) return;
        const preview = find("DetailPreview"); preview.innerHTML = '<img alt="">'; const image = preview.querySelector("img"); image.alt = item.name; image.dataset.memeImage = item.id; image.dataset.variant = "original"; image.src = url;
        find("PreviewVariant").textContent = "原图预览";
      } catch (error) { fail(error); }
      finally { if (button.isConnected) button.disabled = false; }
    };
    if (trash) {
      find("RestoreItem").onclick = () => mutation("item.restore", { ids: [item.id] }, "图片已恢复并回读确认。");
      find("DeleteItem").onclick = async () => { if (await confirmImpact("永久删除图片", [`${item.name}（${item.id}）`], "永久删除", true)) await mutation("item.delete", { ids: [item.id], confirm: true }, "图片已永久删除并回读确认。"); };
    } else {
      const markDirty = () => {
        ui.dirty = find("ItemName").value !== item.name || find("ItemCategory").value !== item.category_id
          || find("ItemEnabled").checked !== (item.enabled !== false) || !memeSameIds(checkedTags("item"), item.tag_ids);
        find("Dirty").hidden = !ui.dirty; find("ItemSave").disabled = find("ItemRevert").disabled = !ui.dirty;
      };
      [find("ItemName"), find("ItemCategory"), find("ItemEnabled")].forEach(input => { input.oninput = markDirty; input.onchange = markDirty; });
      bindTagPicker(host, "item", [...item.tag_ids], markDirty);
      find("ItemRevert").onclick = () => { ui.dirty = false; renderInspector(); };
      find("ItemForm").onsubmit = async event => { event.preventDefault(); await mutation("item.update", { id: item.id, name: find("ItemName").value.trim(), category_id: find("ItemCategory").value, tag_ids: checkedTags("item"), enabled: find("ItemEnabled").checked }, "图片资料已保存并回读确认。"); };
      find("TrashItem").onclick = async () => { if (!discardDraft()) return; if (await confirmImpact("放入回收站", [`${item.name}（${item.id}）`], "放入回收站")) await mutation("item.trash", { ids: [item.id] }, "图片已放入回收站并回读确认。"); };
    }
    bindTabs(host); void hydrateImages(find("DetailPreview"));
  }
  function renderTaxonomy() {
    const tags = ui.tab === "tags", kind = tags ? "tag" : "category", label = tags ? "标签" : "分类";
    const rows = tags ? ui.snapshot.tags : ui.snapshot.categories;
    const editing = rows.find(row => row.id === ui.taxonomyId);
    const used = id => ui.snapshot.items.filter(item => !item.deleted && (tags ? item.tag_ids.includes(id) : item.category_id === id));
    find("Body").innerHTML = `<section class="memeTaxonomy"><form id="memeTaxonomyForm" class="memeTaxonomyForm"><h3>${editing ? "编辑" : "新建"}${label}</h3><label for="memeTaxonomyName">名称</label><input id="memeTaxonomyName" maxlength="32" required value="${escapeHtml(editing?.name || "")}"><label class="memeEnabled"><input id="memeTaxonomyEnabled" type="checkbox" ${editing?.enabled !== false ? "checked" : ""}>启用</label><button type="submit" disabled>${memeIcon(editing ? "save" : "plus")}<span>${editing ? "保存" : "创建"}</span></button>${editing ? memeButton("TaxonomyCancel", "close", "取消编辑", 'class="secondary"') : ""}</form><div class="memeTableScroll"><table class="memeTable"><thead><tr><th>${label}</th><th>使用中图片数</th><th>状态</th><th>操作</th></tr></thead><tbody>${rows.map(row => `<tr><td><strong>${escapeHtml(row.name)}</strong><small>${escapeHtml(row.id)}</small></td><td>${used(row.id).length}</td><td>${row.enabled === false ? "已禁用" : "启用"}</td><td><div class="memeRowActions"><button type="button" class="secondary" data-meme-tax-edit="${escapeHtml(row.id)}">编辑</button>${tags && rows.length > 1 ? `<select data-meme-merge-target="${escapeHtml(row.id)}" aria-label="${escapeHtml(row.name)} 合并目标">${options(rows.filter(target => target.id !== row.id), "", "合并到…")}</select><button type="button" class="secondary" data-meme-tax-merge="${escapeHtml(row.id)}">合并</button>` : ""}<button type="button" class="secondary memeIconButton" data-meme-tax-delete="${escapeHtml(row.id)}" title="${used(row.id).length ? label + "仍有关联图片" : "删除" + label}" aria-label="删除${escapeHtml(row.name)}" ${used(row.id).length ? "disabled" : ""}>${memeIcon("trash")}</button></div></td></tr>`).join("")}</tbody></table></div>${rows.length ? "" : `<div class="memeEmpty"><h3>暂无${label}</h3></div>`}</section>`;
    const form = find("TaxonomyForm");
    form.oninput = form.onchange = () => {
      ui.dirty = find("TaxonomyName").value !== (editing?.name || "") || find("TaxonomyEnabled").checked !== (editing?.enabled !== false);
      form.querySelector('[type="submit"]').disabled = !ui.dirty || !find("TaxonomyName").value.trim();
    };
    form.onsubmit = async event => {
      event.preventDefault(); const payload = { name: find("TaxonomyName").value.normalize("NFKC").trim(), enabled: find("TaxonomyEnabled").checked };
      if (editing) payload.id = editing.id;
      await mutation(kind + (editing ? ".update" : ".create"), payload, `${label}已保存并回读确认。`, () => { ui.taxonomyId = null; });
    };
    if (editing) find("TaxonomyCancel").onclick = () => { if (discardDraft()) { ui.dirty = false; ui.taxonomyId = null; renderTaxonomy(); } };
    find("Body").querySelectorAll("[data-meme-tax-edit]").forEach(button => { button.onclick = () => { if (!discardDraft()) return; ui.dirty = false; ui.taxonomyId = button.dataset.memeTaxEdit; renderTaxonomy(); find("TaxonomyName").focus(); }; });
    find("Body").querySelectorAll("[data-meme-tax-delete]").forEach(button => { button.onclick = async () => { if (!discardDraft()) return; const row = rows.find(entry => entry.id === button.dataset.memeTaxDelete); if (await confirmImpact("删除空" + label, [row.name], "删除")) await mutation(kind + ".delete", { id: row.id }, `${label}已删除并回读确认。`, () => { ui.taxonomyId = null; }); }; });
    find("Body").querySelectorAll("[data-meme-tax-merge]").forEach(button => { button.onclick = async () => {
      if (!discardDraft()) return;
      const id = button.dataset.memeTaxMerge, target_id = [...app.querySelectorAll("[data-meme-merge-target]")].find(node => node.dataset.memeMergeTarget === id).value;
      if (!target_id) { tell("请选择合并目标。", "bad"); return; }
      const source = rows.find(row => row.id === id), target = rows.find(row => row.id === target_id), affected = used(id);
      if (await confirmImpact(`将“${source.name}”合并到“${target.name}”`, affected.length ? affected.map(item => `${item.name}（${item.id}）`) : ["无关联图片"], "确认合并"))
        await mutation("tag.merge", { id, target_id }, "标签已合并并回读确认。", () => { ui.taxonomyId = null; });
    }; });
  }
  function renderCommands() {
    const profile = ui.snapshot.command_profile;
    const fields = [["prefix", "命令前缀"], ["category", "分类关键字"], ["tags", "标签关键字"], ["id", "编号关键字"], ["separator", "标签分隔符"]];
    find("Body").innerHTML = `<section class="memeCommands"><form id="memeCommandForm"><div class="memeCommandFields">${fields.map(([key, label]) => `<label>${label}<input data-meme-command="${key}" value="${escapeHtml(profile[key])}" maxlength="24" required autocomplete="off"></label>`).join("")}</div><div class="memeFormActions"><button type="submit" disabled>${memeIcon("save")}<span>保存指令</span></button>${memeButton("CommandRevert", "undo", "放弃本页修改", 'class="secondary" disabled')}${memeButton("CommandDefaults", "undo", "填入默认值", 'class="secondary"')}</div></form><section class="memeCommandPreview"><h3>指令预览</h3><pre id="memeCommandPreview"></pre></section></section>`;
    const readProfile = () => Object.fromEntries([...app.querySelectorAll("[data-meme-command]")].map(input => [input.dataset.memeCommand, input.value]));
    const preview = () => {
      const current = readProfile(), category = ui.snapshot.categories.find(row => row.enabled !== false)?.name || "分类名称";
      ui.dirty = fields.some(([key]) => current[key] !== profile[key]);
      find("CommandForm").querySelector('[type="submit"]').disabled = find("CommandRevert").disabled = !ui.dirty;
      find("CommandDefaults").disabled = fields.every(([key]) => current[key] === memeDefaultProfile[key]);
      const names = ui.snapshot.tags.filter(row => row.enabled !== false).slice(0, 2).map(row => row.name);
      find("CommandPreview").textContent = `${current.prefix} ${current.category}：${category}\n${current.prefix} ${current.tags}：${names.length ? names.join(current.separator) : ["标签一", "标签二"].join(current.separator)}\n${current.prefix} ${current.id}：${ui.snapshot.items.find(item => !item.deleted)?.id || "图片编号"}`;
    };
    find("CommandForm").oninput = preview;
    find("CommandForm").onsubmit = async event => { event.preventDefault(); if (ui.dirty) await mutation("command.update", { profile: readProfile() }, "指令设置已保存并回读确认。"); };
    find("CommandRevert").onclick = () => { ui.dirty = false; renderCommands(); };
    find("CommandDefaults").onclick = () => { app.querySelectorAll("[data-meme-command]").forEach(input => { input.value = memeDefaultProfile[input.dataset.memeCommand]; }); ui.dirty = true; preview(); };
    preview();
  }

  app.innerHTML = `<div class="pageShell memePage"><div class="memeLoading" aria-busy="true" aria-label="正在读取图库">${Array.from({ length: 6 }, () => '<span></span>').join("")}</div><div id="memeNotice" class="status memeNotice" role="status"></div></div>`;
  mountV3PageFrame();
  try { acceptSnapshot(await api("/api/memes")); render(); }
  catch (error) { app.querySelector(".memeLoading")?.remove(); tell("图库载入失败：" + (error.message || String(error)), "bad"); const button = document.createElement("button"); button.type = "button"; button.className = "secondary"; button.textContent = "重新载入"; button.onclick = () => loadMemeLibraryV3(); app.querySelector(".memePage").append(button); }
}
