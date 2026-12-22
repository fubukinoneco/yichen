let debugControlsViewCleanup = null;

async function loadDebugControls() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  if (debugControlsViewCleanup) debugControlsViewCleanup();
  app.innerHTML = `<div class="settings-page-actions">
    <div class="v3RefreshToolbar settings-actions"><button type="button" class="secondary iconButton settings-icon-button" data-refresh-now title="刷新" aria-label="刷新">${typeof settingsNativeIcon === "function" ? settingsNativeIcon("refresh") : "↻"}</button></div></div>
    <section class="settings-group" aria-busy="true">
      <label class="toggleOption"><input id="xingshiDebugEnabled" type="checkbox" disabled>显示记忆与认知（星识云图）的详细错误信息</label>
      <div id="xingshiDebugStatus" class="mini" role="status" aria-live="polite">正在读取</div>
    </section>`;
  const control = app.querySelector("#xingshiDebugEnabled");
  const status = app.querySelector("#xingshiDebugStatus");
  const refresh = app.querySelector("[data-refresh-now]");
  const section = control.closest("section");
  const savedStatus = (value) => {
    const sync = { not_connected: "宿主未接入", waiting: "等待宿主同步", synced: "宿主已同步" };
    return `${value.xingshi_debug.details_enabled ? "已保存：开启" : "已保存：关闭"} · ${sync[value.effective?.host_sync] || "宿主未接入"}`;
  };
  let settings, active = true, busy = false, timer = null, reader = null, refreshOnVisible = false;
  const isCurrent = () => active && viewScope.isCurrent() && app.querySelector("#xingshiDebugEnabled") === control;
  const stopReading = () => {
    clearTimeout(timer);
    timer = null;
    reader?.abort();
  };
  const cleanup = () => {
    active = false;
    stopReading();
    window.removeEventListener("pagehide", cleanup);
    document.removeEventListener("visibilitychange", visibilityChanged);
    if (debugControlsViewCleanup === cleanup) debugControlsViewCleanup = null;
  };
  const schedule = () => {
    clearTimeout(timer);
    timer = null;
    if (isCurrent() && !document.hidden && settings?.effective?.host_sync === "waiting") {
      timer = setTimeout(read, 5000);
    }
  };
  const setBusy = value => {
    busy = value;
    control.disabled = value || !settings;
    refresh.disabled = value;
    section.setAttribute("aria-busy", String(value));
  };
  const applySettings = value => {
    settings = value;
    control.checked = settings.xingshi_debug.details_enabled === true;
    status.className = "mini";
    status.textContent = savedStatus(settings);
  };
  const read = async () => {
    if (!isCurrent() || document.hidden || busy) return;
    refreshOnVisible = false;
    clearTimeout(timer);
    timer = null;
    const request = new AbortController();
    reader = request;
    setBusy(true);
    try {
      const value = await api("/api/debug/settings", { signal: request.signal });
      if (isCurrent() && !request.signal.aborted) applySettings(value);
    } catch (error) {
      if (isCurrent() && !request.signal.aborted) {
        status.className = "message error";
        status.textContent = `${settings ? "状态刷新失败" : "读取失败"}：${error.message}`;
      }
    } finally {
      reader = null;
      if (isCurrent()) {
        setBusy(false);
        if (refreshOnVisible && !document.hidden) void read();
        else schedule();
      }
    }
  };
  const visibilityChanged = () => {
    stopReading();
    refreshOnVisible = !document.hidden;
    if (refreshOnVisible && isCurrent()) void read();
  };
  debugControlsViewCleanup = cleanup;
  viewScope.onCleanup(cleanup);
  viewScope.onBeforeLeave(() => busy ? { kind: "block", message: "正在读取或保存调试设置，请等待结果。" } : null);
  window.addEventListener("pagehide", cleanup, { once: true });
  document.addEventListener("visibilitychange", visibilityChanged);
  refresh.onclick = read;
  control.onchange = async () => {
    if (!isCurrent() || busy || !settings) return;
    const previous = settings.xingshi_debug.details_enabled === true;
    clearTimeout(timer);
    timer = null;
    setBusy(true);
    status.className = "mini";
    status.textContent = "正在保存";
    try {
      const result = await api("/api/debug/settings", {
        method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({
          expected_revision: settings.revision,
          xingshi_debug: { details_enabled: control.checked },
        }),
      });
      if (isCurrent()) applySettings(result.settings);
    } catch (error) {
      if (isCurrent()) {
        control.checked = previous;
        status.className = "message error";
        status.textContent = `未保存，请刷新后重试：${error.message}`;
      }
    } finally {
      if (isCurrent()) {
        setBusy(false);
        if (refreshOnVisible && !document.hidden) void read();
        else schedule();
      }
    }
  };
  await read();
}
