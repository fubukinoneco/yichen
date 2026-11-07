import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  FirewallErrorNotice,
  firewallFailure,
  POWERSHELL_INSTALL_COMMAND,
  POWERSHELL_INSTALL_URL,
  ServerNetworkFirewallView,
} from "../src/components/server/server-network-firewall-view.js";
import {
  createWindowsFirewallRuntime,
  type WindowsFirewallCommandInvoker,
  type WindowsFirewallStatus,
} from "../src/platform/windows-firewall-runtime.js";

const componentSource = readFileSync(
  resolve(
    process.cwd(),
    "apps/yichen-desktop-ui/src/components/server/server-network-firewall-view.tsx",
  ),
  "utf8",
);

test("server network firewall starts from the cached startup snapshot", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkFirewallView serviceScope="server" />,
  );

  assert.match(html, /正在读取启动时防火墙快照/);
  assert.match(html, />检测状态</);
  assert.doesNotMatch(html, /type="checkbox"/);
});

test("missing PowerShell offers the official manual installation without executing it", () => {
  const failure = firewallFailure(
    new Error("windows.firewall.powershell_unavailable"),
    "detect",
  );
  const html = renderToStaticMarkup(<FirewallErrorNotice failure={failure} />);
  assert.equal(failure.needsPowerShell, true);
  assert.match(html, /未找到 PowerShell 7/);
  assert.ok(html.includes(POWERSHELL_INSTALL_URL));
  assert.ok(html.includes(`>${POWERSHELL_INSTALL_URL}</a>`));
  assert.ok(html.includes(POWERSHELL_INSTALL_COMMAND));
  assert.match(html, /复制安装命令/);
  assert.match(html, /不会自动安装或执行此命令/);
  assert.match(html, /若系统没有 winget/);
  assert.match(
    componentSource,
    /navigator\.clipboard\.writeText\(\s*POWERSHELL_INSTALL_COMMAND\s*,?\s*\)/,
  );
});

test("firewall query failures remain unknown rather than claiming rules are closed", () => {
  for (const operation of ["detect", "service"] as const) {
    const failure = firewallFailure(
      new Error("windows.firewall.query_access_denied"),
      operation,
    );
    assert.match(failure.message, /Windows 拒绝读取防火墙规则/);
    assert.match(failure.message, /状态未知/);
    assert.equal(failure.needsPowerShell, false);
    const html = renderToStaticMarkup(
      <FirewallErrorNotice failure={failure} />,
    );
    assert.doesNotMatch(html, /winget install|入站已关闭/);
  }
  assert.match(
    firewallFailure(
      new Error("windows.firewall.query_command_unavailable"),
      "detect",
    ).message,
    /NetSecurity/,
  );
});

test("initial cached query failures and manual refreshes retain the same error detail", () => {
  const load = componentSource.slice(
    componentSource.indexOf("useEffect(() =>"),
    componentSource.indexOf("async function detectStatus()"),
  );
  assert.match(load, /setError\(firewallFailure\(cause, "detect"\)\)/);
  const refresh = componentSource.slice(
    componentSource.indexOf("async function detectStatus()"),
    componentSource.indexOf("async function setServiceEnabled"),
  );
  assert.match(refresh, /setError\(firewallFailure\(cause, "detect"\)\)/);
});

test("automatic display reads the cache and only explicit detection refreshes it", () => {
  assert.match(componentSource, /\buseEffect\b/);
  assert.equal(
    (componentSource.match(/runtime\.status\(serviceScope\)/g) ?? []).length,
    1,
  );
  assert.equal(
    (componentSource.match(/runtime\.refresh\(serviceScope\)/g) ?? []).length,
    1,
  );
  const detectStart = componentSource.indexOf("async function detectStatus()");
  const serviceStart = componentSource.indexOf(
    "async function setServiceEnabled",
  );
  assert.ok(detectStart >= 0);
  assert.ok(serviceStart > detectStart);
  assert.match(
    componentSource.slice(detectStart, serviceStart),
    /await runtime\.refresh\(serviceScope\)/,
  );
});

test("server network firewall exposes one service-level switch", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkFirewallView
      serviceScope="personal_device"
      initialStatus={{
        schema_version: 1,
        supported: true,
        can_manage: true,
        requires_elevation: true,
        service_scope: "personal_device",
        inbound: { enabled: true, managed: true },
        outbound: { enabled: false, managed: true },
        outbound_shared: true,
      }}
    />,
  );

  assert.match(html, /Windows 防火墙/);
  assert.match(html, /个人设备服务的入站规则与共享出站许可/);
  assert.match(html, /允许易辰网络连接/);
  assert.match(html, /入站已开放 · 出站已关闭/);
  assert.match(html, /统一修复/);
  assert.match(html, /管理员确认/);
  assert.match(html, /出站规则由个人设备与服务器服务共享/);
  assert.equal((html.match(/type="checkbox"/g) ?? []).length, 1);
  assert.equal((html.match(/aria-checked="mixed"/g) ?? []).length, 1);
  assert.equal((html.match(/checked=""/g) ?? []).length, 1);
});

test("shared outbound rule does not make a stopped service look inconsistent", () => {
  const html = renderToStaticMarkup(
    <ServerNetworkFirewallView
      serviceScope="server"
      initialStatus={{
        schema_version: 1,
        supported: true,
        can_manage: true,
        requires_elevation: true,
        service_scope: "server",
        inbound: { enabled: false, managed: true },
        outbound: { enabled: true, managed: true },
        outbound_shared: true,
      }}
    />,
  );

  assert.match(html, /入站已关闭 · 出站已开放/);
  assert.doesNotMatch(html, /aria-checked="mixed"/);
  assert.doesNotMatch(html, /统一修复/);
  assert.doesNotMatch(html, /checked=""/);
});

test("firewall runtime updates inbound and outbound through one command", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const status: WindowsFirewallStatus = {
    schema_version: 1,
    supported: true,
    can_manage: true,
    requires_elevation: true,
    service_scope: "server",
    inbound: { enabled: true, managed: true },
    outbound: { enabled: true, managed: true },
    outbound_shared: true,
  };
  const invoker: WindowsFirewallCommandInvoker = async (
    tauri,
    protocol,
    payload,
  ) => {
    calls.push({ tauri, protocol, payload });
    return status as never;
  };
  const runtime = createWindowsFirewallRuntime(invoker);

  await runtime.setServiceEnabled("server", true);

  assert.deepEqual(calls, [
    {
      tauri: "windows_firewall_set_service_enabled",
      protocol: "windows.firewall.service_enabled_set",
      payload: { service_scope: "server", enabled: true },
    },
  ]);
});

test("cached reads and manual refreshes are explicit in the status request", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const status: WindowsFirewallStatus = {
    schema_version: 1,
    supported: true,
    can_manage: true,
    requires_elevation: false,
    service_scope: "server",
    inbound: { enabled: false, managed: true },
    outbound: { enabled: false, managed: true },
    outbound_shared: true,
  };
  const runtime = createWindowsFirewallRuntime(
    async (tauri, protocol, payload) => {
      calls.push({ tauri, protocol, payload });
      return status as never;
    },
  );

  await runtime.status("server");
  await runtime.refresh("server");

  assert.deepEqual(calls, [
    {
      tauri: "windows_firewall_status",
      protocol: "windows.firewall.status",
      payload: { service_scope: "server", refresh: false },
    },
    {
      tauri: "windows_firewall_status",
      protocol: "windows.firewall.status",
      payload: { service_scope: "server", refresh: true },
    },
  ]);
});
