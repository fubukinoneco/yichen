const xingshiExternalAccess = (() => {
  let status = null, epoch = 0, pending = null, timer = null;
  let presented = true, closed = false, refresh = null, unbindRefresh = null, recovering = false, refreshNeeded = false;
  let lastVisible = !document.hidden;
  const disabled = new Map();
  const key = value => value ? JSON.stringify([value.person_id, value.personal_workspace_id,
    value.runtime_generation, value.lifecycle_token, value.state]) : "unknown";
  const visible = () => !closed && presented && !document.hidden;
  const dataView = () => (typeof v3View !== "undefined" && v3View.startsWith("xingshi-")
    && !["xingshi-overview", "xingshi-canvas", "xingshi-social-permissions", "xingshi-social-admins", "xingshi-social-governance"].includes(v3View))
    || location.pathname === "/xingshi/data";
  const observes = () => dataView() || (typeof v3View !== "undefined"
    && (v3View === "xingshi-overview" || v3View.startsWith("persona-"))) || location.pathname === "/hub";
  const available = () => visible() && status?.state === "available";
  const reason = () => status?.state === "locked"
    ? "认知整理尚未结束，数据浏览、修改及迁移暂时锁定。"
    : "暂不能确认认知整理状态，已暂停数据访问。请等待状态恢复。";
  const apply = () => {
    if (typeof app === "undefined" || !app?.querySelectorAll) return;
    if (typeof settingsNavigationRetired !== "undefined" && settingsNavigationRetired) return;
    if (app.firstElementChild?.hasAttribute("inert")) return;
    for (const control of disabled.keys()) if (!control.isConnected) disabled.delete(control);
    if (!observes()) return;
    const data = dataView();
    const targets = data ? [...app.querySelectorAll("button,input,textarea,select")] : [];
    targets.push(...document.querySelectorAll(
      "[data-manual-start='monthly_backup'],#xingshiMigrationExport,#xingshiMigrationImport,#xingshiMigrationConfirm,#xingshiMigrationResume,#xingshiMigrationSave,#xingshiMigrationScopeConfirmed,#xingshiMigrationPassword,#promptSource,#promptWorkMode,#toolPromptSource,#toolPromptWorkMode,.formalMemoryDialog [data-memory-update],.formalMemoryDialog [data-memory-tombstone],.formalMemoryDialog [data-memory-reload],.formalMemoryDialog [data-memory-accept-version],.formalMemoryDialog [data-x-memory-path],.formalMemoryDialog [data-x-memory-type],.formalMemoryDialog [data-x-memory-value]",
    ));
    if (data) targets.push(...document.querySelectorAll("[data-save-confirm]"));
    for (const control of targets) {
      if (!available()) {
        if (!disabled.has(control)) disabled.set(control, { disabled: control.disabled, title: control.title });
        if (!control.disabled) control.disabled = true;
        if (control.title !== reason()) control.title = reason();
      }
    }
    if (available()) {
      for (const [control, original] of disabled) {
        if (control.isConnected) { control.disabled = original.disabled; control.title = original.title; }
      }
      disabled.clear();
    }
    let notice = app.querySelector("[data-xingshi-access-state]");
    if (!available()) {
      const host = app.querySelector(".pageShell") || app;
      if (!notice) {
        notice = document.createElement("p");
        notice.className = "status";
        notice.dataset.xingshiAccessState = "true";
        notice.setAttribute("role", "status");
        notice.setAttribute("aria-live", "polite");
        host.prepend(notice);
      }
      if (notice.textContent !== reason()) notice.textContent = reason();
    } else if (notice) notice.remove();
  };
  const publish = value => {
    const previous = status;
    if (key(value) !== key(status)) {
      epoch += 1;
      if (previous) refreshNeeded = true;
    }
    status = value;
    apply();
    window.dispatchEvent(new Event("xingshi-external-access"));
    if (refreshNeeded && visible() && value?.state === "available" && refresh && !recovering) {
      const recover = refresh;
      refreshNeeded = false;
      recovering = true;
      Promise.resolve().then(() => {
        if (refresh === recover) return recover();
      }).catch(() => {}).finally(() => { recovering = false; });
    }
  };
  const fail = error => {
    const code = String(error?.code || error?.message || error);
    if (code.includes("external_access_locked")) publish({ state: "locked" });
    else if (code.includes("external_access_") || code.includes("session_changed") || code.includes("offline_recovery")) publish(null);
  };
  const observe = () => {
    if (!visible()) return Promise.reject(xingshiFormalHostError("xingshi.formal.external_access_unknown"));
    if (pending) return pending;
    const start = epoch, scope = JSON.stringify(xingshiFormalDisplayScope);
    pending = xingshiFormalHostRequestRaw("external_access_status", {}).then(value => {
      if (!visible() || start !== epoch || scope !== JSON.stringify(xingshiFormalDisplayScope))
        throw xingshiFormalHostError("xingshi.formal.external_access_changed");
      if (value?.schema_version !== 1 || !["available", "locked", "unknown"].includes(value.state)
        || !Number.isSafeInteger(value.runtime_generation) || value.runtime_generation < 0
        || !Number.isSafeInteger(value.observed_at_unix_ms) || value.observed_at_unix_ms <= 0
        || !xingshiFormalDisplayScope || value.person_id !== xingshiFormalDisplayScope.person_id
        || value.personal_workspace_id !== xingshiFormalDisplayScope.personal_workspace_id
        || (value.state !== "unknown" && typeof value.lifecycle_token !== "string"))
        throw xingshiFormalHostError("xingshi.formal.external_access_unknown");
      publish(value);
      return value;
    }).catch(error => { if (start === epoch) publish(null); throw error; })
      .finally(() => { pending = null; });
    return pending;
  };
  const ensure = async () => {
    await observe();
    if (!available()) throw xingshiFormalHostError(status?.state === "locked"
      ? "xingshi.formal.external_access_locked" : "xingshi.formal.external_access_unknown");
    return epoch;
  };
  const assertCurrent = lease => {
    if (!available() || lease !== epoch) throw xingshiFormalHostError("xingshi.formal.external_access_changed");
  };
  const guard = async request => {
    const lease = await ensure();
    try { const result = await request(); assertCurrent(lease); return result; }
    catch (error) {
      // An obsolete response cannot invalidate a newer, confirmed access lease.
      if (lease === epoch) fail(error);
      throw error;
    }
  };
  const stop = () => { if (timer !== null) clearTimeout(timer); timer = null; };
  const schedule = () => {
    stop();
    if (!visible() || !observes()) return;
    timer = setTimeout(async () => {
      timer = null;
      if (!visible() || !observes()) return;
      try { await observe(); } catch (_) {}
      schedule();
    }, 2000);
  };
  const presentation = (value, force = false) => {
    presented = value;
    const nextVisible = visible();
    if (!force && nextVisible === lastVisible) return;
    lastVisible = nextVisible;
    if (status || refresh) refreshNeeded = true;
    epoch += 1;
    status = null;
    stop(); apply();
    if (visible() && observes()) {
      observe().catch(() => {}).finally(schedule);
    }
  };
  window.addEventListener("xingshi-formal-display-scope", () => presentation(presented, true));
  document.addEventListener("visibilitychange", () => presentation(presented));
  window.addEventListener("pagehide", () => { closed = true; presentation(false); });
  window.addEventListener("pageshow", () => { closed = false; presentation(true); });
  if (typeof MutationObserver !== "undefined") {
    new MutationObserver(records => {
      for (const record of records) {
        const original = disabled.get(record.target);
        if (original && record.attributeName === "disabled" && !record.target.disabled) original.disabled = false;
      }
      apply();
    }).observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["disabled"] });
  }
  Promise.resolve().then(() => { apply(); schedule(); });
  return { ensure, guard, assertCurrent, epoch: () => epoch, available, reason, dataView, observe,
    presentation, apply,
    viewChanged: () => {
      stop();
      if (!visible() || !observes()) return;
      if (available()) schedule();
      else observe().catch(() => {}).finally(schedule);
    },
    bindView: callback => {
      unbindRefresh?.();
      refresh = callback;
      if (!available()) refreshNeeded = true;
      if (typeof registerSettingsPageCleanup === "function") unbindRefresh = registerSettingsPageCleanup(() => {
        if (refresh === callback) { refresh = null; refreshNeeded = false; unbindRefresh = null; }
      });
    } };
})();
