import { useEffect, useRef } from "react";

import { LIVE2D_STATUS_EVENT } from "../modules/live2d/live2d-host.js";
import { browserRuntime } from "../platform/browser-runtime.js";
import {
  type NotificationLevel,
  publishNotification,
} from "./notification-center.js";

export type ResourceIndexSystemMessageKind =
  | "normal_wait"
  | "action_required"
  | "failure";

const NORMAL_RESOURCE_INDEX_CODES = new Set([
  "resource.index_attempt_running",
  "resource.index_invocation_resuming",
  "resource.index_execution_interrupted",
  "resource.index_recovery_pending",
  "resource.index_pause_requested",
  "resource.index_pausing",
  "resource.index_cancel_requested",
  "resource.index_committing",
  "resource.index_llm_submit_failed",
  "resource.index_llm_poll_failed",
  "resource.index_model_still_processing",
  "resource.index_model_invocation_timed_out",
  "resource.index_external_evidence_still_processing",
  "resource.index_external_evidence_invocation_timed_out",
  "resource.index_session_interrupted",
  "resource.index_worker_shutdown",
]);

const ACTION_REQUIRED_RESOURCE_INDEX_CODES = new Set([
  "resource.index_waiting_for_confirmation",
  "resource.index_waiting_for_default_model",
  "resource.index_waiting_for_bound_model",
  "resource.index_credential_unavailable",
  "resource.index_model_output_budget_exhausted",
  "resource.index_llm_output_invalid",
  "resource.index_accepted_invocation_not_found",
  "resource.index_ambiguous_submission_not_found",
  "resource.index_source_changed",
  "resource.index_source_entry_limit_exceeded",
  "resource.index_source_depth_limit_exceeded",
]);

const FAILURE_RESOURCE_INDEX_CODES = new Set([
  "resource.index_storage_unavailable",
  "resource.index_write_failed",
  "resource.index_llm_route_unresolved",
  "resource.index_llm_route_mismatch",
]);

const NORMAL_RESOURCE_INDEX_MESSAGES = [
  "工作台任务尚未返回完整输出",
  "外部信息任务仍在处理",
  "模型任务超过本次调用总时限",
  "外部信息任务超过本次调用总时限",
  "索引节点正在运行",
  "正在从最近确定检查点继续",
  "上次运行中断，等待从检查点恢复",
  "正在恢复上次未完成的索引任务",
  "等待资源索引执行器继续任务",
  "等待可用模型渠道",
  "正在等待对话工作台返回模型列表",
  "正在到达安全暂停点",
  "正在安全取消",
  "正在验证并提交完整索引",
  "模型请求暂未送达，等待重试",
  "模型连接暂时中断，等待重连",
  "模型响应超时，等待重试",
  "模型执行失败，等待重试",
  "模型任务中止，等待重试",
  "凭证写入暂未完成，等待重试",
];

const ACTION_REQUIRED_RESOURCE_INDEX_MESSAGES = [
  "等待确认资源项分类",
  "等待配置默认模型",
  "等待指定模型恢复可用",
  "资源凭证暂不可用",
  "模型的推理耗尽了输出额度",
  "模型返回内容未通过字段协议校验",
];

export function useSystemNotifications(
  commandErrors: Readonly<Record<string, string | undefined>>,
  beichenErrorCode: string | null,
): void {
  const lastFailureFingerprints = useRef(new Map<string, string>());
  const seenBrowserNotices = useRef(new Set<string>());
  const lastLive2dFailure = useRef<string | null>(null);

  useEffect(() => {
    const currentFailures = new Map<
      string,
      Readonly<{
        source: string;
        message: string;
        level: NotificationLevel;
      }>
    >();
    for (const [source, message] of Object.entries(commandErrors)) {
      if (message === undefined || message.length === 0) continue;
      if (!shouldBridgeCommandFailure(source, message)) continue;
      currentFailures.set(`command:${source}`, {
        source: notificationSource(source),
        message,
        level: commandFailureNotificationLevel(message),
      });
    }
    if (beichenErrorCode !== null) {
      currentFailures.set("beichen", {
        source: "北辰中枢",
        message: beichenNotificationMessage(beichenErrorCode),
        level: "error",
      });
    }
    for (const [key, failure] of currentFailures) {
      const fingerprint = systemNotificationSemanticFingerprint(
        failure.source,
        failure.message,
      );
      if (lastFailureFingerprints.current.get(key) === fingerprint) continue;
      publishNotification({
        ...failure,
        durationMs: 4_000,
      });
    }
    lastFailureFingerprints.current = new Map(
      [...currentFailures].map(([key, failure]) => [
        key,
        systemNotificationSemanticFingerprint(failure.source, failure.message),
      ]),
    );
  }, [beichenErrorCode, commandErrors]);

  useEffect(() => {
    let disposed = false;
    let unsubscribe: () => void = () => undefined;
    void browserRuntime
      .subscribe((snapshot) => {
        const currentNoticeKeys = new Set<string>();
        for (const notice of snapshot.blocked_popups) {
          const key = `${notice.browser_instance_id}:${notice.blocked_at_unix_ms}`;
          currentNoticeKeys.add(key);
          if (seenBrowserNotices.current.has(key)) continue;
          publishNotification({
            source: "浏览器",
            message: "网页弹窗已阻止",
            level: "warning",
          });
        }
        seenBrowserNotices.current = currentNoticeKeys;
      })
      .then((remove) => {
        if (disposed) remove();
        else unsubscribe = remove;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unsubscribe();
    };
  }, []);

  useEffect(() => {
    const onStatus = (event: Event) => {
      const detail = (
        event as CustomEvent<
          Readonly<{ status: "ready" | "failed"; message?: string }>
        >
      ).detail;
      if (detail?.status === "ready") {
        lastLive2dFailure.current = null;
        return;
      }
      if (detail?.status !== "failed") return;
      const message = "Live2D 窗口启动失败，请关闭后重新开启";
      if (lastLive2dFailure.current === message) return;
      lastLive2dFailure.current = message;
      publishNotification({
        source: "AI 形象设置",
        message,
        level: "error",
        durationMs: 4_000,
      });
    };
    window.addEventListener(LIVE2D_STATUS_EVENT, onStatus);
    return () => window.removeEventListener(LIVE2D_STATUS_EVENT, onStatus);
  }, []);
}

export function shouldBridgeCommandFailure(
  source: string,
  message?: string,
): boolean {
  // Component runtime failures are persisted and notified by the diagnostics
  // adapter. Projecting the controller's mirror would create a second toast.
  return (
    source !== "component" &&
    (message === undefined ||
      classifyResourceIndexSystemMessage(message) !== "normal_wait")
  );
}

export function classifyResourceIndexSystemMessage(
  message: string,
): ResourceIndexSystemMessageKind | null {
  const semanticMessage = resourceIndexSemanticMessage(message);
  const code = semanticMessage.match(/resource\.index_[a-z0-9_]+/u)?.[0];
  if (code !== undefined) {
    if (NORMAL_RESOURCE_INDEX_CODES.has(code)) return "normal_wait";
    if (ACTION_REQUIRED_RESOURCE_INDEX_CODES.has(code)) {
      return "action_required";
    }
    if (FAILURE_RESOURCE_INDEX_CODES.has(code)) return "failure";
  }
  if (
    NORMAL_RESOURCE_INDEX_MESSAGES.some((prefix) =>
      semanticMessage.startsWith(prefix),
    )
  ) {
    return "normal_wait";
  }
  if (
    ACTION_REQUIRED_RESOURCE_INDEX_MESSAGES.some((prefix) =>
      semanticMessage.startsWith(prefix),
    ) ||
    semanticMessage.includes("系统已停止自动重提")
  ) {
    return "action_required";
  }
  if (semanticMessage.startsWith("索引任务状态读取失败")) return "failure";
  return null;
}

export function commandFailureNotificationLevel(
  message: string,
): NotificationLevel {
  return classifyResourceIndexSystemMessage(message) === "action_required"
    ? "warning"
    : "error";
}

export function systemNotificationSemanticFingerprint(
  source: string,
  message: string,
): string {
  return `${source.trim()}:${resourceIndexSemanticMessage(message)}`;
}

function resourceIndexSemanticMessage(message: string): string {
  const normalized = message.trim().replace(/\s+/gu, " ");
  const retrySuffix = normalized.search(/[；;]\s*下次恢复\s*/u);
  return retrySuffix < 0 ? normalized : normalized.slice(0, retrySuffix);
}

function notificationSource(source: string): string {
  if (source === "logout") return "身份系统";
  if (source === "layout") return "桌面布局";
  if (source === "component") return "组件系统";
  if (source === "workspace") return "工作区";
  if (source === "exit") return "易辰退出";
  if (source === "mode" || source === "autostart" || source === "visual") {
    return "易辰设置";
  }
  return source || "易辰";
}

function beichenNotificationMessage(code: string): string {
  switch (code) {
    case "beichen.not_running":
    case "beichen.runtime_unavailable":
      return "北辰中枢（AI）还没准备好";
    case "beichen.request_timed_out":
      return "等待北辰中枢（AI）回复超时";
    case "beichen.conversation_busy":
      return "上一条消息仍在处理中";
    case "beichen.conversation_queue_full":
      return "北辰中枢（AI）的消息队列已满，请稍后再试";
    case "beichen.request_cancelled":
      return "已停止生成";
    case "beichen.conversation_history_unavailable":
      return "对话记录暂时无法加载";
    case "beichen.repair_mode_active":
      return "北辰中枢正处于安全修复模式";
    case "beichen.attachment_limit_exceeded":
      return "本次添加的附件数量超过限制";
    case "beichen.attachment_too_large":
      return "附件超过大小限制";
    case "beichen.attachment_stage_failed":
      return "无法读取所选附件";
    case "beichen.attachment_save_failed":
      return "附件保存失败";
    case "beichen.attachment_discard_failed":
      return "附件移除失败";
    default:
      return `消息处理失败（错误码：${code}）`;
  }
}
