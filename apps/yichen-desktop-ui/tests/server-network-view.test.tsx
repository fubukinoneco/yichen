import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";
import { ServerNetworkOperationProgress } from "../src/components/server/server-network-operation-progress.js";
import {
  parseServerListenerCapacity,
  ServerNetworkView,
  serverListenerCapacityErrorMessage,
  serverNetworkErrorMessage,
} from "../src/components/server/server-network-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import type { ServerControlListener } from "../src/platform/server-control-runtime.js";

const listener: ServerControlListener = {
  desired_enabled: true,
  enabled: true,
  state: "listening",
  recovery_state: "succeeded",
  listen_addresses: [],
  connection_capacity: 2,
  active_connections: 6,
  rejected_connections: 3,
  worker_spawn_failures: 1,
};

test("server capacity controls preserve active work above a hot-lowered limit", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkView
      serviceScope="server"
      listener={listener}
      onSetListenerCapacity={async () => listener}
    />,
  );
  assert.match(
    html,
    /id="server-listener-capacity"[^>]*min="1"[^>]*max="128"[^>]*step="1"[^>]*value="2"/,
  );
  assert.match(html, /处理中连接<\/dt><dd>6<\/dd>/);
  assert.match(html, /容量拒绝累计<\/dt><dd>3<\/dd>/);
  assert.match(html, /线程创建失败累计<\/dt><dd>1<\/dd>/);
  assert.match(html, /保存容量/);
  assert.doesNotMatch(html, /在线人数|正在保存互联端口|128 个用户/);
  const personal = renderToStaticMarkup(
    <ServerNetworkView
      serviceScope="personal_device"
      listener={listener}
      onSetListenerCapacity={async () => listener}
    />,
  );
  assert.doesNotMatch(
    personal,
    /server-listener-capacity|保存容量|容量拒绝累计/,
  );
});

test("capacity draft guards reject out-of-range and non-integer values before invocation", () => {
  for (const value of ["1", "32", "128"])
    assert.equal(parseServerListenerCapacity(value), Number(value));
  for (const value of [
    "",
    "0",
    "129",
    "65535",
    "32.5",
    "-1",
    "1e2",
    " 32 ",
    "Infinity",
  ]) {
    assert.equal(parseServerListenerCapacity(value), null, value);
  }
});

test("capacity errors distinguish validation, workspace changes and persistence failures", () => {
  assert.match(
    serverListenerCapacityErrorMessage(
      new DesktopRuntimeError(
        "server.listener_capacity_invalid",
        "trace-capacity",
      ),
    ),
    /1-128/,
  );
  assert.match(
    serverListenerCapacityErrorMessage(
      new DesktopRuntimeError(
        "remote.request_context_changed",
        "trace-capacity",
      ),
    ),
    /身份或服务器已改变/,
  );
  assert.match(
    serverListenerCapacityErrorMessage(
      new DesktopRuntimeError(
        "server.listener_capacity_preference_unavailable",
        "trace-capacity",
      ),
    ),
    /目录权限/,
  );
  assert.match(
    serverListenerCapacityErrorMessage(
      new DesktopRuntimeError(
        "server.listener_capacity_preference_invalid",
        "trace-capacity",
      ),
    ),
    /设置文件不可读/,
  );
  assert.match(
    serverListenerCapacityErrorMessage(
      new DesktopRuntimeError(
        "server.owner_authentication_required",
        "trace-capacity",
      ),
    ),
    /服务器所有者/,
  );
});

test("personal device network page exposes only its editable port", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkView
      serviceScope="personal_device"
      initialSettings={{
        schema_version: 1,
        revision: 7,
        personal_device_port: 31_450,
        circle_server_port: 31_451,
        personal_device_port_locked: false,
        circle_server_port_locked: false,
      }}
    />,
  );

  assert.match(html, /个人设备端口/);
  assert.match(html, /value="31450"/);
  assert.doesNotMatch(html, /value="31451"/);
  assert.equal((html.match(/type="number"/g) ?? []).length, 1);
  assert.doesNotMatch(html, /type="number"[^>]*disabled/);
  assert.match(html, /正在读取启动时防火墙快照/);
});

test("a transient legacy lock remains visible while an operation is active", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkView
      serviceScope="server"
      initialSettings={{
        schema_version: 1,
        revision: 3,
        personal_device_port: 28_450,
        circle_server_port: 28_451,
        personal_device_port_locked: false,
        circle_server_port_locked: true,
      }}
    />,
  );

  assert.match(html, /服务运行中或配置已固定/);
  assert.match(html, /id="circle-server-port"[^>]*disabled/);
});

test("equal port drafts are rejected before save", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkView
      serviceScope="server"
      initialSettings={{
        schema_version: 1,
        revision: 1,
        personal_device_port: 30_000,
        circle_server_port: 30_000,
        personal_device_port_locked: false,
        circle_server_port_locked: false,
      }}
    />,
  );

  assert.match(html, /个人设备端口和服务器端口不能相同/);
  assert.match(html, /保存端口/);
  assert.match(html, /disabled=""/);
});

test("stable desktop error codes produce actionable port messages", () => {
  assert.equal(
    serverNetworkErrorMessage(
      new DesktopRuntimeError(
        "interconnect.network.port_unavailable",
        "trace-port",
      ),
    ),
    "所选端口已被占用或被 Windows 保留，请更换端口",
  );
  assert.equal(
    serverNetworkErrorMessage(
      new DesktopRuntimeError(
        "interconnect.network.server_port_locked",
        "trace-lock",
      ),
    ),
    "服务器监听正在切换端口，请稍后重试",
  );
  assert.equal(
    serverNetworkErrorMessage(
      new DesktopRuntimeError(
        "windows.firewall.elevation_denied",
        "trace-firewall-auth",
      ),
    ),
    "未获得 Windows 管理员授权，端口未保存",
  );
  assert.equal(
    serverNetworkErrorMessage(
      new DesktopRuntimeError(
        "windows.firewall.apply_timeout",
        "trace-firewall-timeout",
      ),
    ),
    "关闭旧端口防火墙规则超时，端口未保存",
  );
});

test("port save progress previews firewall cleanup and its deadline", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkOperationProgress
      title="正在保存互联端口"
      detail="将先删除旧入站放行，再保存新端口；新端口不会自动开放"
      durationSeconds={60}
    />,
  );

  assert.match(html, /role="dialog"/);
  assert.match(html, /正在保存互联端口/);
  assert.match(html, /删除旧入站放行/);
  assert.match(html, /新端口不会自动开放/);
  assert.match(html, /剩余 60 秒/);
});
