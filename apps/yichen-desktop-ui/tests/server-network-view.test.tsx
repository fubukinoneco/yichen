import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";

import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ServerNetworkOperationProgress } from "../src/components/server/server-network-operation-progress.js";
import {
  parseServerListenerCapacity,
  ServerNetworkView,
  serverListenerCapacityErrorMessage,
  serverNetworkErrorMessage,
} from "../src/components/server/server-network-view.js";
import type {
  InterconnectNetworkRuntimePort,
  InterconnectNetworkSettingsSnapshot,
} from "../src/platform/interconnect-network-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import type { ServerControlListener } from "../src/platform/server-control-runtime.js";
import { windowsFirewallRuntime } from "../src/platform/windows-firewall-runtime.js";

const networkSettings: InterconnectNetworkSettingsSnapshot = {
  schema_version: 1,
  revision: 7,
  personal_device_port: 28450,
  circle_server_port: 28451,
  listen_scope: "all_interfaces",
  personal_device_port_locked: false,
  circle_server_port_locked: false,
};

type NetworkUpdate = Parameters<InterconnectNetworkRuntimePort["update"]>[0];

async function mountNetworkForm(
  t: TestContext,
  serviceScope: "personal_device" | "server",
  initialSettings: InterconnectNetworkSettingsSnapshot,
  validateUpdate?: (request: NetworkUpdate) => void,
) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const document: Document = dom.window.document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, value });
  }
  t.mock.method(windowsFirewallRuntime, "status", async () => {
    throw new Error("fixture.no_native_firewall");
  });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(document.getElementById("root")!);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  });

  const requests: NetworkUpdate[] = [];
  let snapshot = initialSettings;
  const runtime: InterconnectNetworkRuntimePort = {
    status: async () => snapshot,
    update: async (request) => {
      requests.push(request);
      validateUpdate?.(request);
      snapshot = {
        ...snapshot,
        revision: snapshot.revision + 1,
        personal_device_port: request.personal_device_port,
        circle_server_port: request.circle_server_port,
        listen_scope: request.listen_scope ?? snapshot.listen_scope,
      };
      return snapshot;
    },
  };
  await act(async () => root.render(
    <ServerNetworkView {...{ serviceScope, initialSettings, runtime }} />,
  ));

  const port = (id: string) => {
    const input = document.querySelector<HTMLInputElement>(`#${id}`);
    assert.ok(input, id);
    return input;
  };
  const saveButton = () => {
    const button = document.querySelector<HTMLButtonElement>(".interconnect-port-savebar button");
    assert.ok(button);
    return button;
  };
  return {
    document,
    requests,
    port,
    saveButton,
    portIds: () => Array.from(document.querySelectorAll(".interconnect-port-grid input"), ({ id }) => id),
    selectScope: (value: InterconnectNetworkSettingsSnapshot["listen_scope"]) => act(async () => {
      const select = document.querySelector<HTMLSelectElement>(".interconnect-port-grid select");
      assert.ok(select);
      select.value = value;
      select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    }),
    editPort: (id: string, value: string) => act(async () => {
      const input = port(id);
      assert.ok(!input.disabled, id);
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(input, value);
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    }),
    save: () => act(async () => saveButton().click()),
  };
}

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
        listen_scope: "all_interfaces",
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
        listen_scope: "all_interfaces",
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
        listen_scope: "all_interfaces",
        personal_device_port_locked: false,
        circle_server_port_locked: false,
      }}
    />,
  );

  assert.match(html, /个人设备端口和服务器端口不能相同/);
  assert.match(html, /保存网络设置/);
  assert.match(html, /disabled=""/);
});

test("both network pages show the same loopback scope without mounting firewall controls", () => {
  const settings = {
    schema_version: 1,
    revision: 4,
    personal_device_port: 28_450,
    circle_server_port: 28_451,
    personal_device_port_locked: false,
    circle_server_port_locked: false,
    listen_scope: "loopback_only",
  } satisfies InterconnectNetworkSettingsSnapshot;
  for (const serviceScope of ["personal_device", "server"] as const) {
    const markup = renderToStaticMarkup(
      <ServerNetworkView serviceScope={serviceScope} initialSettings={settings} />,
    );
    assert.match(markup, /监听范围/);
    assert.match(markup, /同时适用于个人设备和服务器/);
    assert.match(markup, /value="loopback_only" selected="">仅本机/);
    assert.match(markup, /仅本机监听不查询或更改防火墙规则/);
    assert.doesNotMatch(markup, /检测防火墙|正在读取启动时防火墙快照/);
  }
});

for (const serviceScope of ["personal_device", "server"] as const) {
  test(`${serviceScope}: changing the shared scope saves both visible ports atomically`, async (t) => {
    const personal = serviceScope === "personal_device";
    const primaryId = personal ? "personal-device-port" : "circle-server-port";
    const companionId = personal ? "circle-server-port" : "personal-device-port";
    const initial = {
      ...networkSettings,
      listen_scope: personal ? "all_interfaces" : "loopback_only",
    } satisfies InterconnectNetworkSettingsSnapshot;
    const nextScope = personal ? "loopback_only" : "all_interfaces";
    const companionPort = personal ? 28451 : 28450;
    const form = await mountNetworkForm(t, serviceScope, initial, (request) => {
      const submittedCompanion = personal ? request.circle_server_port : request.personal_device_port;
      if (submittedCompanion === companionPort) {
        throw new DesktopRuntimeError("interconnect.network.port_unavailable", "trace-conflict");
      }
    });

    assert.deepEqual(form.portIds(), [primaryId]);
    await form.editPort(primaryId, "28452");
    await form.selectScope(nextScope);
    assert.deepEqual(form.portIds(), [primaryId, companionId]);
    assert.equal(form.port(companionId).value, String(companionPort));
    await form.save();
    assert.match(form.document.querySelector(".interconnect-port-error")?.textContent ?? "", /请检查个人设备和服务器的两个端口/u);
    assert.equal(form.port(primaryId).value, "28452", "failed save keeps both drafts");

    await form.editPort(companionId, "28452");
    assert.equal(form.saveButton().disabled, true);
    await form.editPort(companionId, "28453");
    await form.save();
    assert.deepEqual(form.requests, [
      {
        expected_revision: 7,
        personal_device_port: personal ? 28452 : companionPort,
        circle_server_port: personal ? companionPort : 28452,
        listen_scope: nextScope,
      },
      {
        expected_revision: 7,
        personal_device_port: personal ? 28452 : 28453,
        circle_server_port: personal ? 28453 : 28452,
        listen_scope: nextScope,
      },
    ]);
    assert.deepEqual(form.portIds(), [primaryId]);
    assert.match(form.document.querySelector(".interconnect-port-savebar")?.textContent ?? "", /两项服务的监听范围已保存/u);
  });
}

test("reverting the shared scope drops only the companion port draft", async (t) => {
  const form = await mountNetworkForm(t, "personal_device", networkSettings);
  await form.editPort("personal-device-port", "28452");
  await form.selectScope("loopback_only");
  await form.editPort("circle-server-port", "28453");
  await form.selectScope("all_interfaces");
  assert.deepEqual(form.portIds(), ["personal-device-port"]);

  await form.selectScope("loopback_only");
  assert.equal(form.port("circle-server-port").value, "28451");
  await form.editPort("circle-server-port", "1000");
  assert.equal(form.saveButton().disabled, true);
  await form.selectScope("all_interfaces");
  assert.equal(form.port("personal-device-port").value, "28452");
  await form.save();
  assert.deepEqual(form.requests, [{
    expected_revision: 7,
    personal_device_port: 28452,
    circle_server_port: 28451,
  }]);
});

test("a companion port retains its own lock without blocking an unchanged port", async (t) => {
  const form = await mountNetworkForm(t, "server", {
    ...networkSettings,
    personal_device_port_locked: true,
  });
  await form.selectScope("loopback_only");
  assert.equal(form.port("personal-device-port").disabled, true);
  assert.equal(form.port("circle-server-port").disabled, false);
  await form.save();
  assert.deepEqual(form.requests, [{
    expected_revision: 7,
    personal_device_port: 28450,
    circle_server_port: 28451,
    listen_scope: "loopback_only",
  }]);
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
