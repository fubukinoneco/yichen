import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  captureNotificationHistory,
  clearNotificationHistory,
  getNotificationSnapshot,
  publishNotification,
  subscribeNotifications,
} from "../src/notifications/notification-center.js";
import {
  NotificationHistoryPage,
  NotificationLayer,
  NotificationSidebar,
} from "../src/notifications/notification-views.js";

test("notification center applies the standard duration, ordering and bounds", () => {
  clearNotificationHistory();
  let updates = 0;
  const unsubscribe = subscribeNotifications(() => {
    updates += 1;
  });

  publishNotification({ source: " 桌面布局 ", message: " 已保存 " });
  publishNotification({
    source: "浏览器",
    message: "弹窗已阻止",
    level: "warning",
    durationMs: 60_000,
  });

  const snapshot = getNotificationSnapshot();
  assert.equal(snapshot.length, 2);
  assert.equal(snapshot[0]?.source, "浏览器");
  assert.equal(snapshot[0]?.durationMs, 30_000);
  assert.equal(snapshot[1]?.source, "桌面布局");
  assert.equal(snapshot[1]?.durationMs, 2_000);
  assert.equal(updates, 2);

  unsubscribe();
  clearNotificationHistory();
});

test("notification sidebar and full page project the shared structured history", () => {
  clearNotificationHistory();
  publishNotification({
    source: "北辰中枢",
    message: "请求已中断",
    level: "error",
  });

  const sidebar = renderToStaticMarkup(<NotificationSidebar />);
  const fullPage = renderToStaticMarkup(<NotificationHistoryPage />);
  const layer = renderToStaticMarkup(<NotificationLayer />);
  assert.match(sidebar, /（北辰中枢：请求已中断）/);
  assert.match(fullPage, /<th>来源<\/th>/);
  assert.match(fullPage, /<td>错误<\/td>/);
  assert.match(layer, /class="notification-layer"/);
  assert.match(layer, /data-duration-ms="2000"/);

  clearNotificationHistory();
});

test("full-page history keeps its open-time snapshot until reopened", () => {
  clearNotificationHistory();
  publishNotification({ source: "桌面布局", message: "第一条" });
  const openedPageSnapshot = captureNotificationHistory();

  publishNotification({ source: "浏览器", message: "第二条" });

  assert.deepEqual(
    openedPageSnapshot.map((item) => item.message),
    ["第一条"],
  );
  assert.deepEqual(
    captureNotificationHistory().map((item) => item.message),
    ["第二条", "第一条"],
  );
  clearNotificationHistory();
});
