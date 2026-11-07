let sequencePackageFrameScope = null;
let sequencePackageFrameRetired = false;
const sequencePackageScope = () => JSON.stringify(xingshiFormalDisplayScope);
window.addEventListener("xingshi-formal-display-scope", () => {
  if (sequencePackageFrameScope !== null && sequencePackageFrameScope !== sequencePackageScope()) {
    sequencePackageFrameRetired = true;
    if (typeof v3View !== "undefined" && v3View.startsWith("sequence-")) {
      app.innerHTML = '<div class="emptyState">工作区已切换，请重新打开序轨页。</div>';
      return;
    }
    const detail = byId("sequenceDetailBody"), list = byId("sequenceDetailList");
    if (list) list.innerHTML = "";
    if (detail) detail.innerHTML = '<div class="emptyState">工作区已切换，请重新打开序轨页。</div>';
  }
});

async function sequencePackageReadyScope() {
  if (embedded && window.parent !== window) {
    await xingshiFormalWaitForReady();
    if (!xingshiFormalDisplayScope) throw new Error("当前工作区尚未就绪");
  }
  if (sequencePackageFrameRetired) throw new Error("工作区已切换，请重新打开序轨页");
  const scope = sequencePackageScope();
  if (sequencePackageFrameScope === null) sequencePackageFrameScope = scope;
  return scope;
}

const sequencePackageScopeCurrent = (scope) => !sequencePackageFrameRetired && scope === sequencePackageScope();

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
