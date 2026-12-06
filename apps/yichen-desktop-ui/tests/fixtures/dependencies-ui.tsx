import { createRoot } from "react-dom/client";
import { DependencySettings } from "../../src/components/settings/dependencies.js";
import type { DependencyJob, DependencyView } from "../../src/platform/dependencies-runtime.js";

const root = createRoot(document.getElementById("root")!);
let key = 0;
let cache: DependencyView = { schema_version: 1, current_build_id: "test-build", current_catalog_sha256: null,
  stale: false, last_success: null, last_error: null };
const calls: string[] = [];
let job: DependencyJob | null = null;
let complete: (() => void) | null = null;
let held = false;
let jobRead: Promise<void> | null = null;
let releaseJob: (() => void) | undefined;
let next: DependencyView | null = null;
Object.assign(window, {
  __TAURI_INTERNALS__: { invoke: async (name: string, { request }: any) => {
    if (name !== "desktop_dependencies" || request.command !== "desktop.dependencies") throw new Error("Unexpected command");
    const operation = request.payload.operation;
    calls.push(operation);
    if (operation === "job" && jobRead) await jobRead;
    if (operation === "check") {
      if (held) await new Promise<void>(resolve => { complete = resolve; });
      if (next) cache = next;
    }
    if (operation === "start") {
      if (Object.keys(request.payload).length !== 1) throw new Error("Renderer cannot supply external arguments");
      job = { phase: "running", output: "Preparing the isolated environment\n", output_truncated: false,
        output_incomplete: false, exit_code: null, code: null };
    }
    return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
      outcome: { status: "succeeded", data: operation === "start" || operation === "job" ? job : cache } };
  } },
  dependencyFixture: {
    calls, setCache: (value: DependencyView) => { cache = value; },
    hold: (value: DependencyView) => { held = true; next = value; },
    holdJob: () => { jobRead = new Promise<void>(resolve => { releaseJob = resolve; }); },
    releaseJob: () => { releaseJob?.(); jobRead = null; },
    release: () => { held = false; complete?.(); complete = null; },
    setNext: (value: DependencyView) => { next = value; },
    setJob: (value: DependencyJob) => { job = value; },
    mount: () => root.render(<DependencySettings key={++key} personId="test-owner" />),
    hide: () => root.render(null),
  },
});
(window as any).dependencyFixture.mount();
