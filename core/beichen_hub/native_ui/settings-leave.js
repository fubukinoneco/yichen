(() => {
  if (!embedded || window.parent === window) return;
  const documentId = crypto.randomUUID();
  const requestIdPattern = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
  window.addEventListener("message", event => {
    if (event.source !== window.parent || !xingshiFormalParentOrigin || event.origin !== xingshiFormalParentOrigin) return;
    const request = event.data, scope = xingshiFormalDisplayScope, expected = request?.expected;
    if (request?.source !== "yichen.desktop.beichen_settings_ui" || request.version !== 1
        || request.kind !== "inspect_leave" || typeof request.request_id !== "string"
        || !requestIdPattern.test(request.request_id) || !scope || !settingsView.active
        || settingsNavigationRetired || !v3View) return;
    const claimed = request.display_scope;
    if (claimed?.person_id !== scope.person_id || claimed.personal_workspace_id !== scope.personal_workspace_id
        || claimed.identity_epoch !== scope.identity_epoch || claimed.worker_generation !== scope.worker_generation) return;
    const viewSequence = settingsView.sequence;
    if (expected !== undefined && (expected?.document_id !== documentId || expected.view_sequence !== viewSequence)) return;
    // This channel reports UI state only. It cannot submit, discard, or authorize anything.
    const { block, confirmations } = inspectSettingsNavigation(true);
    event.source.postMessage({
      source: "yichen.beichen.settings_ui", version: 1, kind: "leave_state",
      request_id: request.request_id, document_id: documentId, view_sequence: viewSequence,
      state: block ? "blocked" : confirmations.length ? "dirty" : "clean",
    }, event.origin);
  });
})();
