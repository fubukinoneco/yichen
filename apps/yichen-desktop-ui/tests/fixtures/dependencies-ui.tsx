import { createRoot } from "react-dom/client";
import { DependencySettings } from "../../src/components/settings/dependencies.js";
import type { DependencyCache } from "../../src/platform/dependencies-runtime.js";

const root = createRoot(document.getElementById("root")!);
let key = 0;
let cache: DependencyCache = { schema_version: 1, current_build_id: "test-build", current_catalog_sha256: null,
  stale: false, last_success: null, last_error: null };
const calls: string[] = [];
const launchedFamilies: string[] = [];
let complete: (() => void) | null = null;
let held = false;
let next: DependencyCache | null = null;
let launchError = false;
Object.assign(window, {
  __TAURI_INTERNALS__: { invoke: async (name: string, { request }: any) => {
    if (name !== "desktop_dependencies" || request.command !== "desktop.dependencies") throw new Error("Unexpected command");
    const operation = request.payload.operation;
    calls.push(operation);
    if (operation === "check") {
      if (held) await new Promise<void>(resolve => { complete = resolve; });
      if (next) cache = next;
    }
    if (operation === "launch") {
      launchedFamilies.push(request.payload.family);
      if (launchError) throw "maintenance.dependencies.release_lock_not_admitted";
    }
    return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
      outcome: { status: "succeeded", data: operation === "launch"
        ? { started: true, restart_required: true, installation_complete: false } : cache } };
  } },
  dependencyFixture: {
    calls, launchedFamilies, setCache: (value: DependencyCache) => { cache = value; },
    hold: (value: DependencyCache) => { held = true; next = value; },
    release: () => { held = false; complete?.(); complete = null; },
    setNext: (value: DependencyCache) => { next = value; },
    rejectLaunch: () => { launchError = true; },
    mount: () => root.render(<DependencySettings key={++key} personId="test-owner" />),
    hide: () => root.render(null),
  },
});
(window as any).dependencyFixture.mount();
