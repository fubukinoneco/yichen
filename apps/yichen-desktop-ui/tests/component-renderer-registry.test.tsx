import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ComponentRenderTarget,
  IdentityAuthStatus,
  RuntimeModeStatus,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  registeredComponentRenderers,
  resolveComponentRenderer,
} from "../src/components/component-renderer-registry.js";
import { generatedAuthorRendererDescriptors } from "../src/components/generated-author-renderers.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { WindowContentHost } from "../src/ui/window-layer.js";
import type { DesktopWindowRecord } from "../src/windows/window-state.js";

const expectedRendererIds = [
  ...generatedAuthorRendererDescriptors.map(
    (descriptor) => descriptor.rendererId,
  ),
];

test("component renderer registry exposes one unique declarative table", () => {
  const registrations = registeredComponentRenderers();

  assert.deepEqual(
    registrations.map((registration) => registration.metadata.rendererId),
    expectedRendererIds,
  );
  assert.equal(new Set(expectedRendererIds).size, registrations.length);
  assert.equal(resolveComponentRenderer("renderer.journal_editor"), null);
  assert.equal(resolveComponentRenderer("renderer.journal_reader"), null);
  assert.equal(resolveComponentRenderer("renderer.journal_list"), null);
  for (const retired of [
    "renderer.yichen_journal_document", "renderer.yichen_entry_wordbook_main",
    "renderer.yichen_music_player_main", "renderer.yichen_video_player_main",
    "renderer.yichen_reader_main",
  ]) assert.equal(resolveComponentRenderer(retired), null, `${retired} must remain retired`);
  assert.equal(
    resolveComponentRenderer("renderer.yichen_research_reader_main")?.metadata.featureId,
    "yichen.research_reader",
  );
  assert.equal(resolveComponentRenderer("renderer.unknown"), null);
  assert.ok(Object.isFrozen(registrations));
  assert.ok(
    registrations.every(
      (registration) =>
        Object.isFrozen(registration) &&
        Object.isFrozen(registration.metadata) &&
        Object.isFrozen(registration.metadata.inputs),
    ),
  );
});

test("component window shows a stable suspense state while a renderer loads", () => {
  const html = renderWindow({
    kind: "host_builtin",
    renderer_id: "renderer.yichen_research_reader_main",
  });

  assert.match(html, /data-state="loading"/);
  assert.match(html, /data-renderer-ref="renderer\.yichen_research_reader_main"/);
  assert.match(html, /组件视图加载中/);
  assert.match(html, /研读剧场/);
});

test("component window reports an unregistered renderer instead of going blank", () => {
  const html = renderWindow({
    kind: "host_builtin",
    renderer_id: "renderer.not_registered",
  });

  assert.match(html, /role="alert"/);
  assert.match(html, /data-state="error"/);
  assert.match(html, /data-renderer-ref="renderer\.not_registered"/);
  assert.match(html, /当前渲染目标尚未注册/);
});

test("every registered lazy factory resolves to a React component", async () => {
  for (const registration of registeredComponentRenderers()) {
    const module = await registration.load();
    assert.equal(
      typeof module.default,
      "function",
      registration.metadata.rendererId,
    );
  }
});

test("a remote slot cannot mount a local package or borrow another component's renderer", () => {
  for (const target of [
    { kind: "trusted_local_bundle", bundle_id: "test", export_id: "probe" },
    { kind: "host_builtin", renderer_id: "renderer.yichen_research_reader_main" },
  ] as const) {
    const source = componentWindow(target);
    assert.equal(source.kind, "component_view");
    const html = renderToStaticMarkup(<WindowContentHost
      window={{ ...source, instanceId: "network-instance-123", componentId: "future.canvas" }}
      workspacePage={{ schema_version: 1, workspace_id: "d".repeat(32), kind: "server", display_name: "Test",
        channels: [], fixed_modules: [], missing_components: [], components: [{
          availability: "available", component_id: "future.canvas", service_mode: "workspace_service",
          display_name: "Canvas", required_version: "3.2.1", default_view_id: "main",
        }] }}
      auth={auth} modeStatus={modeStatus} serverRuntimes={serverRuntimes}
      browserOpacityPercent={100} onActivitySelectionChange={() => {}}
    />);
    assert.match(html, /此设备不支持该远程视图/);
    assert.doesNotMatch(html, /组件视图加载中/);
  }
});

test("every registered component renderer can enter its initial render", async () => {
  for (const registration of registeredComponentRenderers()) {
    const module = await registration.load();
    assert.doesNotThrow(
      () =>
        renderToStaticMarkup(
          <module.default
            instanceId={`instance:${registration.metadata.featureId}`}
            viewportStyleId="style:test"
            businessObjectRef={null}
            workspaceId="workspace:test"
            presentation={presentation}
            onActivitySelectionChange={() => {}}
          />,
        ),
      registration.metadata.rendererId,
    );
  }
});

function renderWindow(renderTarget: ComponentRenderTarget): string {
  return renderToStaticMarkup(
    <WindowContentHost
      window={componentWindow(renderTarget)}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      browserOpacityPercent={100}
      onActivitySelectionChange={() => {}}
    />,
  );
}

const presentation = {
  hostKind: "window" as const,
  appContentFullscreen: false,
  setAppContentFullscreen: async () => {},
  isDisplayFullscreen: () => false,
  setDisplayFullscreen: async () => {},
  subscribeDisplayFullscreen: () => () => {},
};

function componentWindow(
  renderTarget: ComponentRenderTarget,
): DesktopWindowRecord {
  return {
    id: "window:component-test",
    desktopId: "desktop.main",
    hidden: false,
    zIndex: 1,
    maximized: false,
    restoreRect: null,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: false,
    title: "Component test",
    rect: { x: 0, y: 0, width: 640, height: 480 },
    minWidth: 320,
    minHeight: 240,
    kind: "component_view",
    contextRef: "component-instance:test",
    bindingId: "binding:test",
    bindingRevision: 1,
    instanceId: "instance:test",
    componentId: "component:test",
    viewId: "view:test",
    desktopSessionId: "desktop-session:test",
    renderTarget,
    viewportStyleId: "component:test.style.default",
    styleProfileRef: "style:test",
    businessObjectRef: null,
  };
}

const auth: IdentityAuthStatus = {
  phase: "authenticated",
  setup_state: "ready",
  identity_count: 1,
  session_kind: "formal_device",
  person_id: "a".repeat(64),
  display_name: "Test user",
  device_id: "b".repeat(32),
  personal_workspace_id: "c".repeat(32),
};

const serverRuntimes = createAuthenticatedServerRuntimeBundle(
  "component-renderer-test",
);

const modeStatus: RuntimeModeStatus = {
  mode: "personal",
  revision: 1,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: false,
    member_registration: false,
    server_forum: false,
    service_gateway: false,
  },
};
