async function renderCurrentSettingsPage() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true };
  app.setAttribute?.("aria-busy", "true");
  try {
    document.body.classList.toggle(
      "xingshi-page",
      path === "/xingshi" || path === "/sequence",
    );
    if (v3View === "basic-status") await loadStatusOverview();
    else if (v3View === "basic-debug") await loadDebugControls();
    else if (v3View === "basic-errors") await loadErrorLog();
    else if (v3View.startsWith("persona-")) await loadPersonaV3();
    else if (v3View === "model-search") await loadSearchChannels();
    else if (v3View.startsWith("model-")) await loadForgeChannels();
    else if (v3View.startsWith("sequence-")) await loadSequence();
    else if (v3View === "xingshi-overview" || v3View === "xingshi-canvas")
      await loadXingshiV2();
    else if (v3View.startsWith("xingshi-")) await loadXingshiData();
    else if (v3View === "external-framework") await loadExternalFrameworkV3();
    else if (v3View.startsWith("qq-")) await loadQQV3();
    else if (v3View.startsWith("automation-")) await loadAutomation();
    else if (path === "/channels") await loadForgeChannels();
    else if (path === "/chat") await loadChat();
    else if (path === "/trace") await loadSettings("records");
    else if (path === "/terminal") await loadSettings("terminal");
    else if (path === "/hub") await loadPersonaV3();
    else if (path === "/settings" || path === "/")
      await loadSettings("activity");
    else if (path === "/sequence") await loadSequence();
    else if (path === "/automation") await loadAutomation();
    else if (path === "/xingshi") await loadXingshiV2();
    else if (path === "/xingshi/data") await loadXingshiData();
    else if (path === "/governance") await loadGovernance();
    else await loadSettings("status");
    if (viewScope.isCurrent()) ensureV3RefreshToolbar();
  } catch (error) {
    if (!viewScope.isCurrent() || error?.name === "AbortError") return;
    app.innerHTML =
      '<div class="message error" role="alert">' + escapeHtml(error.message) + '</div><button type="button" class="secondary" data-settings-retry>重新读取</button>';
    const retry = app.querySelector("[data-settings-retry]");
    if (retry) retry.onclick = () => {
      if (typeof refreshCurrentSettingsPage === "function") void refreshCurrentSettingsPage();
      else location.reload();
    };
    if (typeof xingshiExternalAccess !== "undefined"
      && String(error?.code || error?.message).includes("external_access")) {
      xingshiExternalAccess.bindView(async () => {
        if (v3View.startsWith("xingshi-") && !["xingshi-overview", "xingshi-canvas"].includes(v3View))
          await loadXingshiData();
      });
      xingshiExternalAccess.apply();
    }
  } finally {
    if (viewScope.isCurrent()) app.removeAttribute?.("aria-busy");
  }
}
(async () => {
  initV3Navigation();
  mountV3PageFrame();
  installSettingsNavigation();
  if (!embedded) initFloatingChat();
  await renderCurrentSettingsPage();
})();
