import {
  Bell,
  CheckCircle2,
  CircleAlert,
  Info,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useState, useSyncExternalStore } from "react";

import { effectAttributes } from "../design/effects.js";
import {
  acknowledgeNotification,
  captureNotificationHistory,
  getNotificationSnapshot,
  type SystemNotification,
  subscribeNotifications,
} from "./notification-center.js";

const timeFormatter = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});
const AUTO_TOAST_EXIT_MS = 220;

export function NotificationLayer() {
  const notifications = useNotifications();
  const nowUnixMs = useNotificationLayerClock(notifications);
  const visible = notifications
    .filter((notification) =>
      notification.dismissal === "acknowledge"
        ? notification.acknowledgedAtUnixMs === null
        : notification.createdAtUnixMs +
            notification.durationMs +
            AUTO_TOAST_EXIT_MS >
          nowUnixMs,
    )
    .sort((left, right) => {
      if (left.dismissal === right.dismissal) return 0;
      return left.dismissal === "acknowledge" ? -1 : 1;
    })
    .slice(0, 4);
  return (
    <aside
      className="notification-layer"
      aria-label="系统通知"
      aria-live="polite"
    >
      {visible.map((notification) => (
        <NotificationToast key={notification.id} notification={notification} />
      ))}
    </aside>
  );
}

function NotificationToast({
  notification,
}: Readonly<{ notification: SystemNotification }>) {
  const [closing, setClosing] = useState(false);
  const [expired, setExpired] = useState(false);
  useEffect(() => {
    const releaseVisibility = claimNotificationLayerVisibility();
    if (notification.dismissal === "acknowledge") {
      return releaseVisibility;
    }
    const fadeTimer = window.setTimeout(
      () => setClosing(true),
      notification.durationMs,
    );
    const removeTimer = window.setTimeout(() => {
      releaseVisibility();
      setExpired(true);
    }, notification.durationMs + AUTO_TOAST_EXIT_MS);
    return () => {
      window.clearTimeout(fadeTimer);
      window.clearTimeout(removeTimer);
      releaseVisibility();
    };
  }, [notification.dismissal, notification.durationMs]);
  if (expired || notification.acknowledgedAtUnixMs !== null) return null;
  const Icon = notificationIcon(notification.level);
  return (
    <section
      className="notification-toast"
      data-level={notification.level}
      data-closing={closing}
      data-duration-ms={notification.durationMs}
      data-dismissal={notification.dismissal}
      role={notification.level === "error" ? "alert" : "status"}
    >
      <Icon size={17} aria-hidden="true" />
      <div>
        <strong>{notification.source}</strong>
        <span>{notification.message}</span>
      </div>
      {notification.dismissal === "acknowledge" ? (
        <button
          type="button"
          className="notification-toast__acknowledge"
          onClick={() => void acknowledgeNotification(notification.id)}
          {...effectAttributes("press_feedback")}
        >
          <CheckCircle2 size={15} aria-hidden="true" />
          确认
        </button>
      ) : null}
    </section>
  );
}

export function NotificationSidebar() {
  const notifications = useNotifications();
  return (
    <section className="notification-sidebar" aria-label="通知记录">
      <header className="sidebar-heading">
        <Bell size={20} aria-hidden="true" />
        <div>
          <h1>通知</h1>
          <p>{notifications.length} 条本次运行记录</p>
        </div>
      </header>
      <div className="notification-sidebar-list">
        {notifications.length === 0 ? (
          <p className="notification-empty">暂无通知</p>
        ) : (
          notifications.map((notification) => (
            <div key={notification.id} data-level={notification.level}>
              <time
                dateTime={new Date(notification.createdAtUnixMs).toISOString()}
              >
                {timeFormatter.format(notification.createdAtUnixMs)}
              </time>
              <span>
                （{notification.source}：{notification.message}）
              </span>
              {notification.dismissal === "acknowledge" ? (
                <small>
                  {notification.acknowledgedAtUnixMs === null
                    ? "等待确认"
                    : "已确认"}
                </small>
              ) : null}
            </div>
          ))
        )}
      </div>
    </section>
  );
}

export function NotificationHistoryPage() {
  const [notifications] = useState(captureNotificationHistory);
  return (
    <section
      className="notification-history-page"
      aria-labelledby="notification-history-title"
    >
      <h1 id="notification-history-title">通知记录</h1>
      <table>
        <thead>
          <tr>
            <th>时间</th>
            <th>来源</th>
            <th>级别</th>
            <th>通知</th>
            <th>确认</th>
          </tr>
        </thead>
        <tbody>
          {notifications.map((notification) => (
            <tr key={notification.id}>
              <td>{timeFormatter.format(notification.createdAtUnixMs)}</td>
              <td>{notification.source}</td>
              <td>{levelLabel(notification.level)}</td>
              <td>{notification.message}</td>
              <td>
                {notification.dismissal === "auto"
                  ? "自动关闭"
                  : notification.acknowledgedAtUnixMs === null
                    ? "等待确认"
                    : "已确认"}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {notifications.length === 0 ? <p>暂无通知</p> : null}
    </section>
  );
}

function useNotifications(): ReadonlyArray<SystemNotification> {
  return useSyncExternalStore(
    subscribeNotifications,
    getNotificationSnapshot,
    getNotificationSnapshot,
  );
}

function useNotificationLayerClock(
  notifications: ReadonlyArray<SystemNotification>,
): number {
  const [nowUnixMs, setNowUnixMs] = useState(Date.now);
  useEffect(() => {
    let timer: number | null = null;
    const scheduleNextExpiry = (): void => {
      const now = Date.now();
      setNowUnixMs(now);
      const nextExpiry = notifications.reduce((earliest, notification) => {
        if (notification.dismissal !== "auto") return earliest;
        const expiresAt =
          notification.createdAtUnixMs +
          notification.durationMs +
          AUTO_TOAST_EXIT_MS;
        return expiresAt > now ? Math.min(earliest, expiresAt) : earliest;
      }, Number.POSITIVE_INFINITY);
      if (!Number.isFinite(nextExpiry)) return;
      timer = window.setTimeout(
        () => {
          scheduleNextExpiry();
        },
        Math.max(1, nextExpiry - now + 1),
      );
    };
    scheduleNextExpiry();
    return () => {
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [notifications]);
  return nowUnixMs;
}

function notificationIcon(level: SystemNotification["level"]) {
  if (level === "success") return CheckCircle2;
  if (level === "warning") return TriangleAlert;
  if (level === "error") return CircleAlert;
  return Info;
}

function levelLabel(level: SystemNotification["level"]): string {
  if (level === "success") return "成功";
  if (level === "warning") return "警告";
  if (level === "error") return "错误";
  return "信息";
}

let visibleToastClaims = 0;

function claimNotificationLayerVisibility(): () => void {
  visibleToastClaims += 1;
  syncNotificationLayerVisibility();
  let active = true;
  return () => {
    if (!active) return;
    active = false;
    visibleToastClaims = Math.max(0, visibleToastClaims - 1);
    syncNotificationLayerVisibility();
  };
}

function syncNotificationLayerVisibility(): void {
  if (visibleToastClaims > 0) {
    document.documentElement.dataset.yichenNotificationVisible = "true";
    return;
  }
  delete document.documentElement.dataset.yichenNotificationVisible;
}
