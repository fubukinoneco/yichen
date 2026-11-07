from __future__ import annotations

import json
import subprocess
from pathlib import Path

from playwright.sync_api import Page, sync_playwright


ROOT = Path(__file__).resolve().parents[2]


def _entry_source() -> str:
    workspace_modules = ROOT / "apps" / "yichen-desktop-ui" / "node_modules"
    react_modules = (
        "./apps/yichen-desktop-ui/node_modules"
        if workspace_modules.is_dir()
        else "./node_modules"
    )
    return f'''
import React from "{react_modules}/react/index.js";
import {{ createRoot }} from "{react_modules}/react-dom/client.js";
import {{
  ServerNetworkFirewallView,
}} from "./apps/yichen-desktop-ui/src/components/server/server-network-firewall-view.tsx";
import {{
  ServerControlErrorBoundary,
  ServerControlView,
}} from "./apps/yichen-desktop-ui/src/components/server/server-control-view.tsx";

const snapshot = {{
  schema_version: 1,
  initialized: true,
  server_supported: true,
  server_id: "server-audit",
  workspace_id: "0123456789abcdef0123456789abcdef",
  display_name: "Audit server",
  invitation_code: "audit-invitation",
  join_password_configured: false,
  registration_policy: {{
    schema_version: 1,
    workspace_id: "0123456789abcdef0123456789abcdef",
    revision: 1,
    password_required: false,
    fields: [
      {{
        field_id: "user_nickname",
        title: "Nickname",
        description: "Public name",
        required: true,
        input_kind: "short_text",
        sort_order: 10,
      }},
      {{
        field_id: "application_reason",
        title: "Reason",
        description: "Application reason",
        required: false,
        input_kind: "short_text",
        sort_order: 20,
      }},
    ],
  }},
  policy_generation: 7,
  roles: [
    {{
      role_id: "administrator",
      display_name: "Administrator",
      kind: "administrator",
      rank: 200,
      system_role: true,
    }},
    {{
      role_id: "core_administrator",
      display_name: "Core administrator",
      kind: "core_administrator",
      rank: 300,
      system_role: true,
    }},
    {{
      role_id: "member",
      display_name: "Member",
      kind: "member",
      rank: 100,
      system_role: true,
    }},
  ],
  listener: {{
    desired_enabled: true,
    enabled: true,
    state: "listening",
    recovery_state: "succeeded",
    listen_addresses: ["https://127.0.0.1:28451"],
    tls_fingerprint: null,
    error_code: null,
  }},
  pending_applications: [],
  members: [],
  content: [],
  health: null,
  stale: false,
  stale_reason_code: null,
  refreshed_at_unix_ms: Date.now(),
}};

const personalSnapshot = {{
  schema_version: 1,
  workspaces: {{
    schema_version: 1,
    active_workspace_id: "local",
    entries: [],
  }},
  personal_hosting: {{
    supported: true,
    enabled: false,
    join_password_configured: false,
    listener_state: "stopped",
    invitation_code: null,
    listen_addresses: [],
    tls_fingerprint: null,
    error_code: null,
  }},
  hosting_mode: "server",
}};

const viewProps = {{
  presentation: "full",
  initialPage: "server",
  initialSnapshot: snapshot,
  initialWorkspaceSnapshot: personalSnapshot,
  initialServerPort: 28451,
}};

const uninitializedSnapshot = {{
  ...snapshot,
  initialized: false,
  server_supported: false,
  server_id: null,
  workspace_id: null,
  display_name: null,
  invitation_code: null,
  listener: {{
    desired_enabled: false,
    enabled: false,
    state: "stopped",
    recovery_state: "not_requested",
    listen_addresses: [],
    tls_fingerprint: null,
    error_code: null,
  }},
}};
const blockedReadiness = {{
  schema_version: 1,
  authenticated: true,
  circle_service_available: false,
  server_root_available: true,
  server_workspace_initialized: false,
  can_initialize: false,
  reason: "circle_service_unavailable",
}};
const readyReadiness = {{
  ...blockedReadiness,
  circle_service_available: true,
  can_initialize: true,
  reason: null,
}};
window.__serverModeEnableCalls = 0;
const initializationRuntime = {{
  async readiness() {{
    return window.__serverModeEnableCalls > 0
      ? readyReadiness
      : blockedReadiness;
  }},
  async start() {{
    throw new Error("server creation is outside this interaction probe");
  }},
}};
const uninitializedServerRuntime = {{
  async snapshot() {{
    return {{
      ...uninitializedSnapshot,
      server_supported: window.__serverModeEnableCalls > 0,
    }};
  }},
}};

window.__serverFirewallStatusCalls = [];
const firewallStatus = {{
  schema_version: 1,
  supported: true,
  can_manage: true,
  requires_elevation: false,
  service_scope: "server",
  inbound: {{ enabled: false, managed: true }},
  outbound: {{ enabled: false, managed: true }},
  outbound_shared: true,
}};
const firewallRuntime = {{
  async status(serviceScope) {{
    window.__serverFirewallStatusCalls.push(serviceScope);
    return {{ ...firewallStatus, service_scope: serviceScope }};
  }},
  async setServiceEnabled(serviceScope, enabled) {{
    return {{
      ...firewallStatus,
      service_scope: serviceScope,
      inbound: {{ enabled, managed: true }},
      outbound: {{ enabled, managed: true }},
    }};
  }},
}};

window.__uncaughtServerControlErrors = [];
window.addEventListener("error", (event) => {{
  window.__uncaughtServerControlErrors.push(
    String(event.error?.stack ?? event.message),
  );
}});
window.addEventListener("unhandledrejection", (event) => {{
  window.__uncaughtServerControlErrors.push(
    String(event.reason?.stack ?? event.reason),
  );
}});

const mode = new URLSearchParams(window.location.search).get("mode");
if (mode === "boundary") {{
  window.__allowServerControlRecovery = false;
  function FlakyServerControlChild() {{
    if (!window.__allowServerControlRecovery) {{
      throw new Error("deliberate server-control boundary probe");
    }}
    return <p data-recovered="true">Recovered</p>;
  }}
  createRoot(document.getElementById("boundary-root")).render(
    <ServerControlErrorBoundary presentation="full">
      <FlakyServerControlChild />
    </ServerControlErrorBoundary>,
  );
}} else {{
  createRoot(document.getElementById("role-root")).render(
    <ServerControlView {{...viewProps}} initialTab="roles" />,
  );
  createRoot(document.getElementById("authentication-root")).render(
    <ServerControlView {{...viewProps}} initialTab="authentication" />,
  );
  createRoot(document.getElementById("firewall-root")).render(
    <ServerNetworkFirewallView
      serviceScope="server"
      runtime={{firewallRuntime}}
    />,
  );
  createRoot(document.getElementById("mode-root")).render(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{uninitializedSnapshot}}
      initialWorkspaceSnapshot={{personalSnapshot}}
      initialReadiness={{blockedReadiness}}
      initialServerPort={{28451}}
      serverRuntime={{uninitializedServerRuntime}}
      initializationRuntime={{initializationRuntime}}
      onEnableServerMode={{async () => {{
        window.__serverModeEnableCalls += 1;
        return true;
      }}}}
    />,
  );
}}
'''


def _node_server_source(entry: str) -> str:
    return f'''
import * as esbuild from "esbuild";
import http from "node:http";

const result = await esbuild.build({{
  stdin: {{
    contents: {json.dumps(entry)},
    resolveDir: process.cwd(),
    sourcefile: "server-control-role-interaction.tsx",
    loader: "tsx",
  }},
  bundle: true,
  write: false,
  format: "iife",
  platform: "browser",
  target: "es2022",
  loader: {{ ".css": "empty" }},
  define: {{ "process.env.NODE_ENV": "\\"development\\"" }},
  logLevel: "silent",
}});
const script = result.outputFiles[0].text;
const html = `<!doctype html>
  <meta charset="utf-8">
  <div id="role-root"></div>
  <div id="authentication-root"></div>
  <div id="firewall-root"></div>
  <div id="mode-root"></div>
  <div id="boundary-root"></div>
  <script src="/bundle.js"></script>`;
const server = http.createServer((request, response) => {{
  if (request.url === "/bundle.js") {{
    response.writeHead(200, {{ "content-type": "text/javascript; charset=utf-8" }});
    response.end(script);
    return;
  }}
  response.writeHead(200, {{ "content-type": "text/html; charset=utf-8" }});
  response.end(html);
}});
server.listen(0, "127.0.0.1", () => console.log(server.address().port));
'''


def _assert_control_interactions(page: Page, origin: str) -> None:
    page_errors: list[str] = []
    page.on("pageerror", lambda error: page_errors.append(str(error)))
    page.goto(f"{origin}/?mode=controls", wait_until="networkidle")

    role_rows = page.locator("#role-root .server-role-row")
    role_rows.first.wait_for()
    assert role_rows.count() == 3
    page.locator("#role-root .server-panel-actions button").first.click()
    assert role_rows.count() == 4
    role_name = role_rows.last.locator("input")
    role_name.fill("Edited custom role")
    assert role_name.input_value() == "Edited custom role"

    field = page.locator(
        "#authentication-root .server-registration-field"
    ).nth(1)
    field.wait_for()
    text_inputs = field.locator('input:not([type="checkbox"])')
    text_inputs.nth(0).fill("Edited reason title")
    text_inputs.nth(1).fill("Edited reason description")
    field.locator("select").select_option("long_text")
    field.locator('input[type="checkbox"]').check()

    assert text_inputs.nth(0).input_value() == "Edited reason title"
    assert text_inputs.nth(1).input_value() == "Edited reason description"
    assert field.locator("select").input_value() == "long_text"
    assert field.locator('input[type="checkbox"]').is_checked()

    firewall = page.locator("#firewall-root .server-network-firewall")
    firewall.locator('input[type="checkbox"]').wait_for()
    assert page.evaluate("window.__serverFirewallStatusCalls") == ["server"]
    assert firewall.get_by_role("button", name="重新检测").count() == 1

    mode_view = page.locator("#mode-root")
    enable_mode = mode_view.get_by_role("button", name="启用混合模式")
    enable_mode.wait_for()
    enable_mode.click()
    mode_view.get_by_text("服务器创建条件已就绪").wait_for()
    assert page.evaluate("window.__serverModeEnableCalls") == 1
    assert mode_view.locator('button[type="submit"]').is_enabled()
    assert mode_view.get_by_text("混合模式已启用，可以创建服务器").count() == 1

    assert page_errors == []
    assert page.evaluate("window.__uncaughtServerControlErrors") == []
    assert page.locator("#role-root > *").count() == 1
    assert page.locator("#authentication-root > *").count() == 1


def _assert_boundary_recovery(page: Page, origin: str) -> None:
    page.goto(f"{origin}/?mode=boundary", wait_until="networkidle")
    recovery = page.locator("#boundary-root .server-control-recovery")
    recovery.wait_for()
    assert page.locator("#boundary-root > *").count() == 1
    page.evaluate("window.__allowServerControlRecovery = true")
    recovery.locator("button").click()
    page.locator('#boundary-root [data-recovered="true"]').wait_for()
    assert recovery.count() == 0


def main() -> None:
    server = subprocess.Popen(
        [
            "node",
            "--input-type=module",
            "-e",
            _node_server_source(_entry_source()),
        ],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    try:
        assert server.stdout is not None
        port = server.stdout.readline().strip()
        if not port:
            assert server.stderr is not None
            raise RuntimeError(server.stderr.read())
        origin = f"http://127.0.0.1:{port}"
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(headless=True)
            try:
                _assert_control_interactions(browser.new_page(), origin)
                _assert_boundary_recovery(browser.new_page(), origin)
            finally:
                browser.close()
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            server.kill()
    print("server control role interactions: ok")


if __name__ == "__main__":
    main()
