import { useState } from "react";
import { createRoot } from "react-dom/client";
import type { CommandEnvelope, DesktopClosePreference, RuntimeModeStatus } from "../../../../.tmp/yichen-contracts/index.js";
import type { SettingsSection } from "../../src/app/app-state.js";
import { SettingsContent } from "../../src/components/settings/settings-content.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { defaultVisualPreferences } from "../../src/design/visual-preferences.js";
import type { BeichenRuntimeStatus } from "../../src/platform/beichen-runtime.js";
import type { BeichenSearchChannels } from "../../src/platform/beichen-channels-runtime.js";
import type { DependencyCache } from "../../src/platform/dependencies-runtime.js";
import { desktopLifecycle } from "../../src/platform/desktop-lifecycle.js";
import { useAuthenticatedDesktopStyleSheet } from "../../src/ui/authenticated-desktop-style.js";
import { snapshot } from "./workbench-settings-data.js";

const personId = "settings-fixture";
const personalWorkspaceId = "11111111111111111111111111111111";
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
const beichenStatus: BeichenRuntimeStatus = {
  phase: "normal_ready",
  person_id: personId,
  identity_epoch: 1,
  worker_generation: 1,
  worker_mode: "normal",
  diagnostic_code: null,
  incident: null,
  retryable: false,
};
const dependencyCache: DependencyCache = {
  schema_version: 1,
  current_build_id: "fixture",
  current_catalog_sha256: null,
  stale: false,
  last_success: {
    checked_at_ms: Date.UTC(2026, 0, 1),
    build_id: "fixture",
    catalog_sha256: "0".repeat(64),
    scope: "fixture",
    report: {
      core_ready: false,
      artifacts: [{
        id: "workbench-runtime",
        kind: "runtime",
        required_for_core: true,
        state: "integrity_error",
        reason_code: "fixture.long_diagnostic_code_for_narrow_settings_layout",
        declared_version: "fixture-long-version-id-for-overflow-coverage",
        observed_version: null,
        packaging_preference: "must_bundle",
      }],
    },
    managed: [{
      family: "shared-gpu",
      state: "not_configured",
      active_env_id: null,
      pending_env_id: null,
      blockers: ["reviewed_downloadable_cp310_base_required"],
    }],
  },
  last_error: null,
};
const calls: { name: string; command: string; payload: unknown }[] = [];
let updateNetwork: unknown = { mode: "system" };
const unexpected: string[] = [];
let resolveCloseWrite: (() => void) | undefined;

function unsupported(command: string): never {
  unexpected.push(command);
  throw new Error(`Unexpected fixture command: ${command}`);
}

// Keep the real runtime ports and bridge envelope; replace only the local host.
Object.assign(window, {
  isTauri: true,
  __TAURI_INTERNALS__: Object.freeze({
    async invoke(name: string, { request }: { request: CommandEnvelope<Record<string, unknown>> }) {
      calls.push({ name, command: request.command, payload: request.payload });
      let data: unknown;
      switch (`${name}:${request.command}`) {
        case "desktop_update:desktop.update":
          if (request.payload.operation === "backup_list") data = { listing_id: "local", rows: [] };
          else if (request.payload.operation === "network_get") data = updateNetwork;
          else if (request.payload.operation === "network_set") {
            if (JSON.stringify(request.payload.expected) !== JSON.stringify(updateNetwork))
              throw new Error("maintenance.network.preference_changed");
            updateNetwork = request.payload.policy;
            data = updateNetwork;
          } else if (request.payload.operation === "authorization_status") data = { active: false, device_code: null };
          else if (request.payload.operation === "check") throw new Error("maintenance.network.response_timeout");
          else unsupported(request.command);
          break;
        case "llm_workbench_control_snapshot:llm.control.snapshot":
          data = snapshot;
          break;
        case "llm_workbench_ocr_settings_get:llm.ocr.settings.get":
          data = { protocol: "llm.ocr.v1", revision: 1, enabled: false };
          break;
        case "llm_workbench_ocr_catalog:llm.ocr.catalog":
          data = { protocol: "llm.ocr.v1", checked_at_unix_ms: Date.UTC(2026, 0, 1), models: [] };
          break;
        case "llm_workbench_ocr_default:desktop.llm_workbench.ocr_default":
          if (Object.keys(request.payload).length !== 0) unsupported(request.command);
          data = { default_engine_id: "pp-ocrv5-mobile-cpu" };
          break;
        case "llm_workbench_channel_cache_status:llm.management.channel_cache.status":
          data = { status: "ready", catalog_revision: 4, catalog_sha256: "a".repeat(64), search_revision: 1,
            refreshed_at_unix_ms: Date.UTC(2026, 0, 1), stale: false };
          break;
        case "llm_interactive_voice_settings_get:llm.interactive.voice.settings.get":
          data = { schema_version: "1.0", revision: 1, enabled: { speech_to_text: false, text_to_speech: false },
            model_overrides: {}, shared_model_refs: { speech_to_text: null, text_to_speech: null } };
          break;
        case "llm_workbench_child_model_notes_get:llm.management.child_model_notes.get":
          data = { revision: 1, enabled: true, notes: { "model:main": "适合长文梳理" } };
          break;
        case "conversation_framework_compaction_preferences_get:conversation.framework.compaction.preferences.get":
          data = { revision: 1, retain_percent: 50, max_output_tokens: 32000 };
          break;
        case "beichen_search_channels_snapshot:beichen.search.channels.snapshot":
          data = {
            schema_version: "2.0", revision: 1,
            primary: { beichen: "local_no_api", workbench: "local_no_api" },
            channels: [
              { channel_id: "local_no_api", enabled: true, default_limit: 5, request_timeout_seconds: 15,
                credential_present: false, availability: "available" },
              { channel_id: "deepseek_api", enabled: true, default_limit: 5, request_timeout_seconds: 15,
                credential_present: false, availability: "dormant" },
            ],
          } satisfies BeichenSearchChannels;
          break;
        case "desktop_dependencies:desktop.dependencies":
          if (request.payload.operation === "job") data = null;
          else if (request.payload.operation === "hiyori_status") data = { state: "missing" };
          else if (request.payload.operation === "cache") data = dependencyCache;
          else unsupported(request.command);
          break;
        case "beichen_runtime_status:beichen.runtime_status":
          data = beichenStatus;
          break;
        case "desktop_close_preference_change:desktop.close_preference_change":
          if (request.payload.behavior !== "background" || resolveCloseWrite) unsupported(request.command);
          await new Promise<void>((done) => { resolveCloseWrite = done; });
          data = { behavior: request.payload.behavior } satisfies DesktopClosePreference;
          break;
        default:
          unsupported(`${name}:${request.command}`);
      }
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: { status: "succeeded", data },
      };
    },
  }),
  settingsFixture: {
    calls,
    unexpected,
    releaseCloseWrite() {
      if (!resolveCloseWrite) throw new Error("No pending close preference write");
      const release = resolveCloseWrite;
      resolveCloseWrite = undefined;
      release();
    },
  },
});

const loadBeichen = async () => new URL(`/fixture-beichen#access_token=${"1".repeat(64)}`, location.origin).href;

function SettingsFixture() {
  useApplicationStyleSheet();
  useAuthenticatedDesktopStyleSheet();
  const [section, setSection] = useState<SettingsSection>("general");
  const [closePreference, setClosePreference] = useState<DesktopClosePreference>({ behavior: "ask" });
  return <main style={{ height: "100dvh" }}>
    <SettingsContent
      section={section}
      personId={personId}
      assistantName="北辰"
      personalWorkspaceId={personalWorkspaceId}
      modeStatus={modeStatus}
      autostart={{ enabled: false, launches_in_background: true }}
      closePreference={closePreference}
      visualPreferences={defaultVisualPreferences}
      modeBusy={false}
      autostartBusy={false}
      closePreferenceBusy={false}
      closePreferenceError={null}
      errors={{}}
      onChangeMode={async () => unsupported("mode.change")}
      onChangeAutostart={async () => unsupported("autostart.change")}
      onChangeClosePreference={async (behavior) => {
        setClosePreference(await desktopLifecycle.changeClosePreference(behavior));
        return true;
      }}
      onChangeVisualPreferences={() => unsupported("visual_preferences.change")}
      onLoadBeichenFrontend={loadBeichen}
      onRefreshAiAppearance={() => unsupported("beichen.appearance.refresh")}
      onSelectSection={setSection}
    />
  </main>;
}

createRoot(document.getElementById("root")!).render(<SettingsFixture />);
