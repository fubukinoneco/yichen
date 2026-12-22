const XINGSHI_FORMAL_REQUEST_SOURCE = "yichen.beichen.xingshi_formal";
const XINGSHI_FORMAL_RESPONSE_SOURCE = "yichen.desktop.xingshi_formal";
const xingshiFormalPending = new Map();
let xingshiFormalParentOrigin = null;
let xingshiFormalReadyWaiter = null;
let xingshiFormalReadyResolve = null;
let xingshiFormalReadyTimeout = null;
let xingshiFormalDisplayScope = null;
function xingshiFormalHostError(code) {
  const messages = {
    "xingshi.formal.storage_busy": "星识数据库正忙，暂不能读取此表。请稍后刷新；后台任务仍在继续。",
    "xingshi.formal.diagnostics_busy": "后台正在更新诊断状态，请稍后刷新。",
    "xingshi.offline_recovery_active": "记忆与认知（星识云图）正在进行离线恢复，暂不能读取或修改。请等待恢复结束后刷新。",
    "xingshi.formal.external_access_locked": "认知整理尚未结束，暂不能读取、修改或迁移星识数据。当前输入仍保留。",
    "xingshi.formal.external_access_unknown": "暂不能确认认知整理状态，已暂停数据访问。当前输入仍保留，请等待状态恢复。",
    "xingshi.formal.external_access_changed": "认知整理或身份状态已变化，已停止后续读取并丢弃过期响应。当前输入仍保留。",
    "beichen.operation_busy": "北辰中枢（AI）正在处理其他操作，暂时无法完成当前请求。",
    "beichen.not_ready": "北辰中枢（AI）尚未就绪，暂时无法完成当前请求。",
    "beichen.not_running": "北辰中枢（AI）未运行，暂时无法完成当前请求。",
    "beichen.identity_owner_mismatch": "北辰中枢（AI）的后台身份与当前登录身份不匹配，暂不能继续操作。请确认账号和工作区后再打开。",
    "beichen.request_owner_mismatch": "请求身份不一致，暂不能继续此操作。请确认当前身份。",
    "beichen.request_cancelled": "本次请求已取消。",
    "beichen.state_unavailable": "暂未收到北辰中枢（AI）的状态，当前无法使用此操作。",
    "beichen.request_failed": "北辰中枢（AI）未能处理请求。",
    "beichen.request_timed_out": "请求超时，还不能确认结果。",
    "beichen.ordinary_request_slots_exhausted": "此前有请求仍未返回，北辰中枢（AI）暂不接收新的普通请求。请先核对已有结果，不要重复提交；若持续未恢复，可在北辰中枢设置中选择“重新加载配置（热重载）”。",
    "beichen.settings.work_mode_switch_unconfirmed": "未收到可确认的切换结果，请先读取当前工作模式，不要重复切换。",
    "beichen.runtime_not_started": "北辰中枢（AI）尚未启动，暂时无法完成当前请求。",
    "beichen.settings_request_invalid": "设置请求无效，暂时无法完成此操作。",
    "sidecar.handler_failed": "北辰中枢（AI）的后台未能处理请求。",
    "sidecar.operation_unsupported": "北辰中枢（AI）的后台当前不支持此操作。",
    "xingshi.formal.notebook_read_failed": "未能读取主动笔记，请稍后刷新。",
    "xingshi.formal.notebook_save_failed": "还不能确认笔记是否已保存，当前输入已保留。请先重新读取核对，不要重复提交。",
    "beichen.settings.bridge.command_failed": "暂时无法完成此操作。",
  };
  const error = new Error(messages[code] || code);
  error.code = code;
  return error;
}
window.addEventListener("message", (event) => {
  if (event.source !== window.parent) return;
  const message = event.data;
  if (
    !message ||
    message.source !== XINGSHI_FORMAL_RESPONSE_SOURCE ||
    message.version !== 1
  )
    return;
  if (message.ready === true && event.origin && event.origin !== "null") {
    const scope = message.display_scope;
    const next = scope && [scope.person_id, scope.personal_workspace_id].every(value => typeof value === "string" && value.length > 0 && value.length <= 512)
      && [scope.identity_epoch, scope.worker_generation].every(value => Number.isSafeInteger(value) && value >= 0)
      ? { person_id: scope.person_id, personal_workspace_id: scope.personal_workspace_id, identity_epoch: scope.identity_epoch, worker_generation: scope.worker_generation } : null;
    if (JSON.stringify(next) !== JSON.stringify(xingshiFormalDisplayScope)) {
      xingshiFormalDisplayScope = next;
      window.dispatchEvent(new Event("xingshi-formal-display-scope"));
    }
    xingshiFormalParentOrigin = event.origin;
    if (xingshiFormalReadyResolve) {
      const resolve = xingshiFormalReadyResolve;
      clearTimeout(xingshiFormalReadyTimeout);
      xingshiFormalReadyWaiter = null;
      xingshiFormalReadyResolve = null;
      xingshiFormalReadyTimeout = null;
      resolve(event.origin);
    }
    return;
  }
  if (!xingshiFormalParentOrigin || event.origin !== xingshiFormalParentOrigin)
    return;
  if (typeof message.presentation_visible === "boolean") {
    if (typeof xingshiExternalAccess !== "undefined") xingshiExternalAccess.presentation(message.presentation_visible);
    return;
  }
  const pending = xingshiFormalPending.get(String(message.request_id || ""));
  if (!pending) return;
  xingshiFormalPending.delete(String(message.request_id));
  clearTimeout(pending.timeout);
  if (message.ok === true) {
    pending.resolve(message.result);
    return;
  }
  pending.reject(
    xingshiFormalHostError(String(message.error_code || "xingshi.formal_host_failed")),
  );
});
const xingshiFormalWaitForReady = () => {
  if (xingshiFormalParentOrigin)
    return Promise.resolve(xingshiFormalParentOrigin);
  if (xingshiFormalReadyWaiter) return xingshiFormalReadyWaiter;
  xingshiFormalReadyWaiter = new Promise((resolve, reject) => {
    xingshiFormalReadyResolve = resolve;
    xingshiFormalReadyTimeout = setTimeout(() => {
      if (xingshiFormalReadyWaiter === null) return;
      xingshiFormalReadyWaiter = null;
      xingshiFormalReadyResolve = null;
      xingshiFormalReadyTimeout = null;
      reject(new Error("xingshi.formal_desktop_host_timeout"));
    }, 3000);
  });
  return xingshiFormalReadyWaiter;
};
const xingshiFormalHostRequestRaw = async (action, payload = {}) => {
  if (!embedded || window.parent === window)
    throw new Error("xingshi.formal_desktop_host_unavailable");
  await xingshiFormalWaitForReady();
  return new Promise((resolve, reject) => {
    const requestId = crypto.randomUUID();
    const timeout = setTimeout(() => {
      xingshiFormalPending.delete(requestId);
      reject(new Error("xingshi.formal_desktop_host_timeout"));
    }, action.startsWith("migration_") || action === "backup_reference_open" || action === "repair_confirm" ? 240000 : 10000);
    xingshiFormalPending.set(requestId, { resolve, reject, timeout });
    window.parent.postMessage(
      {
        source: XINGSHI_FORMAL_REQUEST_SOURCE,
        version: 1,
        request_id: requestId,
        action,
        payload,
      },
      xingshiFormalParentOrigin,
    );
  });
};
const XINGSHI_EXTERNAL_DATA_ACTIONS = new Set(["business_query", "business_get", "business_save",
  "memory_maintenance_target", "memory_maintain", "migration_export", "migration_import", "migration_confirm", "migration_save"]);
const xingshiFormalHostRequest = (action, payload = {}) => {
  const data = XINGSHI_EXTERNAL_DATA_ACTIONS.has(action) || (action === "run_once" && payload.task_kind === "monthly_backup");
  return data && typeof xingshiExternalAccess !== "undefined"
    ? xingshiExternalAccess.guard(() => xingshiFormalHostRequestRaw(action, payload))
    : xingshiFormalHostRequestRaw(action, payload);
};
const XINGSHI_ORGANIZER_SCHEDULE_STATUS_VERSION = 2;
const BEICHEN_GOVERNANCE_REQUEST_SOURCE = "yichen.beichen.governance";
const BEICHEN_GOVERNANCE_RESPONSE_SOURCE = "yichen.desktop.governance";
const beichenGovernancePending = new Map();
let beichenGovernanceParentOrigin = null;
let beichenGovernanceReadyWaiter = null;
let beichenGovernanceReadyResolve = null;
let beichenGovernanceReadyTimeout = null;
window.addEventListener("message", (event) => {
  if (event.source !== window.parent) return;
  const message = event.data;
  if (
    !message ||
    message.source !== BEICHEN_GOVERNANCE_RESPONSE_SOURCE ||
    message.version !== 1
  )
    return;
  if (message.ready === true && event.origin && event.origin !== "null") {
    beichenGovernanceParentOrigin = event.origin;
    if (beichenGovernanceReadyResolve) {
      const resolve = beichenGovernanceReadyResolve;
      clearTimeout(beichenGovernanceReadyTimeout);
      beichenGovernanceReadyWaiter = null;
      beichenGovernanceReadyResolve = null;
      beichenGovernanceReadyTimeout = null;
      resolve(event.origin);
    }
    return;
  }
  if (
    !beichenGovernanceParentOrigin ||
    event.origin !== beichenGovernanceParentOrigin
  )
    return;
  const pending = beichenGovernancePending.get(
    String(message.request_id || ""),
  );
  if (!pending) return;
  beichenGovernancePending.delete(String(message.request_id));
  clearTimeout(pending.timeout);
  if (message.ok === true) {
    pending.resolve(message.result);
    return;
  }
  pending.reject(
    new Error(String(message.error_code || "beichen.governance_host_failed")),
  );
});
const beichenGovernanceWaitForReady = () => {
  if (beichenGovernanceParentOrigin)
    return Promise.resolve(beichenGovernanceParentOrigin);
  if (beichenGovernanceReadyWaiter) return beichenGovernanceReadyWaiter;
  beichenGovernanceReadyWaiter = new Promise((resolve, reject) => {
    beichenGovernanceReadyResolve = resolve;
    beichenGovernanceReadyTimeout = setTimeout(() => {
      if (beichenGovernanceReadyWaiter === null) return;
      beichenGovernanceReadyWaiter = null;
      beichenGovernanceReadyResolve = null;
      beichenGovernanceReadyTimeout = null;
      reject(new Error("beichen.governance_desktop_host_timeout"));
    }, 3000);
  });
  return beichenGovernanceReadyWaiter;
};
const beichenGovernanceHostRequest = async (action, payload = {}) => {
  if (!embedded || window.parent === window)
    throw new Error("beichen.governance_desktop_host_unavailable");
  await beichenGovernanceWaitForReady();
  return new Promise((resolve, reject) => {
    const requestId = crypto.randomUUID();
    const timeout = setTimeout(() => {
      beichenGovernancePending.delete(requestId);
      reject(new Error("beichen.governance_desktop_host_timeout"));
    }, 10000);
    beichenGovernancePending.set(requestId, { resolve, reject, timeout });
    window.parent.postMessage(
      {
        source: BEICHEN_GOVERNANCE_REQUEST_SOURCE,
        version: 1,
        request_id: requestId,
        action,
        payload,
      },
      beichenGovernanceParentOrigin,
    );
  });
};

const BEICHEN_SETTINGS_REQUEST_SOURCE = "yichen.beichen.settings";
const BEICHEN_SETTINGS_RESPONSE_SOURCE = "yichen.desktop.beichen_settings";
const beichenSettingsPending = new Map();
let beichenSettingsParentOrigin = null;
let beichenSettingsReadyWaiter = null;
window.addEventListener("message", (event) => {
  if (event.source !== window.parent) return;
  const message = event.data;
  if (
    !message ||
    message.source !== BEICHEN_SETTINGS_RESPONSE_SOURCE ||
    message.version !== 1
  )
    return;
  if (message.ready === true && event.origin && event.origin !== "null") {
    beichenSettingsParentOrigin = event.origin;
    return;
  }
  if (
    !beichenSettingsParentOrigin ||
    event.origin !== beichenSettingsParentOrigin
  )
    return;
  const key = String(message.request_id || "");
  const pending = beichenSettingsPending.get(key);
  if (!pending) return;
  beichenSettingsPending.delete(key);
  clearTimeout(pending.timeout);
  if (message.ok === true) pending.resolve(message.result);
  else
    pending.reject(
      xingshiFormalHostError(String(message.error_code || "beichen.settings.bridge.command_failed")),
    );
});
const beichenSettingsWaitForReady = () => {
  if (beichenSettingsParentOrigin)
    return Promise.resolve(beichenSettingsParentOrigin);
  if (beichenSettingsReadyWaiter) return beichenSettingsReadyWaiter;
  beichenSettingsReadyWaiter = new Promise((resolve, reject) => {
    const started = Date.now();
    const poll = () => {
      if (beichenSettingsParentOrigin) {
        beichenSettingsReadyWaiter = null;
        resolve(beichenSettingsParentOrigin);
        return;
      }
      if (Date.now() - started >= 3000) {
        beichenSettingsReadyWaiter = null;
        reject(new Error("beichen.settings.bridge.host_timeout"));
        return;
      }
      setTimeout(poll, 50);
    };
    poll();
  });
  return beichenSettingsReadyWaiter;
};
const beichenSettingsLocalPickerAvailable = () => embedded && window.parent !== window;
const beichenSettingsHostRequestRaw = async (action, payload = {}) => {
  if (!beichenSettingsLocalPickerAvailable())
    throw new Error("beichen.settings.bridge.host_unavailable");
  await beichenSettingsWaitForReady();
  return new Promise((resolve, reject) => {
    const requestId = crypto.randomUUID();
    // A native file dialog can stay open until the user selects or cancels.
    const timeout = action === "sovits_import" && payload.action === "pick" ? null : setTimeout(() => {
      beichenSettingsPending.delete(requestId);
      reject(new Error("beichen.settings.bridge.host_timeout"));
    }, 10000);
    beichenSettingsPending.set(requestId, { resolve, reject, timeout });
    window.parent.postMessage(
      {
        source: BEICHEN_SETTINGS_REQUEST_SOURCE,
        version: 1,
        request_id: requestId,
        action,
        payload,
      },
      beichenSettingsParentOrigin,
    );
  });
};
const beichenSettingsHostRequest = (action, payload = {}) =>
  ["prompt_read", "notebook_read", "notebook_save"].includes(action) && typeof xingshiExternalAccess !== "undefined"
    ? xingshiExternalAccess.guard(() => beichenSettingsHostRequestRaw(action, payload))
    : beichenSettingsHostRequestRaw(action, payload);
