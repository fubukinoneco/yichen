import { useState } from "react";
import { createRoot } from "react-dom/client";
import { BrowserWindowView } from "../../src/components/browser/browser-window-view.js";
import { Live2dPanel } from "../../src/modules/ai-avatar/ai-avatar-panel.js";
import type { InstanceSnapshot, ModulePort } from "../../src/modules/multimedia/contracts.js";
import { Transport } from "../../src/modules/multimedia/ui/playback.js";
import { ModuleRail, PresentationHeader, ResourceSidebar } from "../../src/modules/multimedia/ui/shell.js";
import type { Perform } from "../../src/modules/multimedia/ui/types.js";
import { DetailDialog } from "../../src/modules/pixel-room/scene/detail-dialog.js";
import type { BrowserSurfaceRuntime } from "../../src/platform/browser-runtime.js";
import "../../src/design/tokens.css";
import "../../src/components/browser/browser-window-view.css";
import "../../src/components/settings/general-settings.css";
import "../../../../core/beichen_hub/native_ui/settings-foundation.css";
import "../../src/modules/multimedia/ui/app.css";
import "../../src/modules/pixel-room/scene/panels.css";

const longTitle = "SyntheticWorkspaceItem".repeat(8);
const browserIds = ["fixture-editable", "fixture-locked", "fixture-document"] as const;
const fixtureUrl = "https://pointer-test.invalid/synthetic-document";
const lockedUrl = `${fixtureUrl}/${longTitle}`;
const ref = { kind: "preview", id: "fixture" } as const;
const instance: InstanceSnapshot = {
  id: "media", name: "媒体样本", mode: "page",
  media: { status: "paused", currentTime: 80, duration: 350, volume: 0.6,
    muted: false, rate: 1, picture: "absent", width: 0, height: 0, error: null },
  current: { ref, title: "离线音频样本", revision: "fixture" },
  queue: [{ id: "track", ref, title: "离线音频样本", availability: "available" }],
  currentEntryId: "track", context: null, repeat: "sequence", note: "", loading: false, message: null,
};
const snapshot = { instances: [instance], activeInstanceId: instance.id, playlists: [], recent: [], notice: null };

const unusedBrowserPort = async (): Promise<never> => { throw new Error("Browser host is not part of the fixture"); };
const browserRuntime: BrowserSurfaceRuntime = {
  snapshot: async () => ({ schema_version: 1, scope: "local_personal", blocked_popups: [],
    instances: browserIds.map((id, index) => ({ browser_instance_id: id,
      current_url: index === 1 ? lockedUrl : fixtureUrl, title: "Synthetic browser surface",
      last_successful_url: fixtureUrl, navigation_state: "ready", execution_state: "running",
      created_at_unix_ms: 1n, last_used_at_unix_ms: 1n,
    })),
  }), navigate: unusedBrowserPort, syncSurface: unusedBrowserPort,
  releaseSurface: unusedBrowserPort, subscribe: async () => () => {}, subscribeSurfaceFocus: async () => () => {},
};

function MediaFixture() {
  const [playing, setPlaying] = useState(false);
  const [transportCalls, setTransportCalls] = useState(0);
  const [closeCalls, setCloseCalls] = useState(0);
  const perform: Perform = (action) => { void action(); };
  // Only real view controls and their local callbacks are mounted: no media element or player port.
  const unexpected = (): never => { throw new Error("Unexpected media command in the controls fixture"); };
  const module: ModulePort = {
    snapshot: () => snapshot,
    togglePlay: async () => { setPlaying((value) => !value); setTransportCalls((count) => count + 1); },
    destroyInstance: () => setCloseCalls((count) => count + 1),
    subscribe: unexpected, createInstance: unexpected, restoreInstance: unexpected, selectInstance: unexpected,
    setMode: unexpected, setNote: unexpected, playPlaylist: unexpected, playEntries: unexpected,
    playResourceQueue: unexpected, playQueueEntry: unexpected, next: unexpected, previous: unexpected,
    seek: unexpected, volume: unexpected, mute: unexpected, rate: unexpected, repeat: unexpected, attach: unexpected,
    createPlaylist: unexpected, renamePlaylist: unexpected, deletePlaylist: unexpected, addToPlaylist: unexpected,
    removeFromPlaylist: unexpected, movePlaylistEntry: unexpected, moveQueueEntry: unexpected,
    removeQueueEntry: unexpected, clearQueue: unexpected, saveQueueAsPlaylist: unexpected,
    reserve: unexpected, notify: unexpected, dismissNotice: unexpected, dispose: unexpected,
  };
  return <div className="mm-app mm-mode-page" data-transport-calls={transportCalls} data-rail-close-calls={closeCalls}>
    <div className="mm-shell">
      <ModuleRail snapshot={snapshot} module={module} perform={perform} />
      <div className="mm-workbench">
        <PresentationHeader instance={instance} module={module} perform={perform} />
        <div className="mm-workspace-body">
          <ResourceSidebar instance={instance} snapshot={snapshot} browser="player" module={module} perform={perform} onBrowse={() => {}} />
          <main className="mm-main">
            <section className="mm-watch-area">
              <div className="mm-player-projection">
                <div className="mm-view-left">
                  <div className="mm-stage" />
                  <Transport instance={{ ...instance, media: { ...instance.media, status: playing ? "playing" : "paused" } }}
                    module={module} perform={perform} compact={false} />
                </div>
              </div>
            </section>
            <section className="mm-lower-panel" />
          </main>
        </div>
      </div>
    </div>
  </div>;
}

function BrowserFixture() {
  return <>
    <div style={{ height: "25%" }}>
      <BrowserWindowView browserInstanceId={browserIds[0]} initialUrl={fixtureUrl} runtime={browserRuntime} />
    </div>
    <div style={{ height: "25%" }}>
      <BrowserWindowView browserInstanceId={browserIds[1]} initialUrl={lockedUrl} addressLocked runtime={browserRuntime} />
    </div>
    <div style={{ height: "25%" }}>
      <BrowserWindowView browserInstanceId={browserIds[2]} initialUrl={null} runtime={browserRuntime}
        document={{ title: longTitle, focus: unusedBrowserPort }} />
    </div>
  </>;
}

function PixelFixture() {
  const [open, setOpen] = useState(false);
  const [closeCalls, setCloseCalls] = useState(0);
  return <div data-detail-close-calls={closeCalls}>
    <button type="button" onClick={() => setOpen(true)}>Open fixture room panel</button>
    {open && <DetailDialog title={`房间面板 ${longTitle}`} onClose={() => { setCloseCalls((count) => count + 1); setOpen(false); }}>
      <div className="pixel-tools-detail-body">离线合成面板</div>
    </DetailDialog>}
  </div>;
}

const target = new URLSearchParams(location.search).get("fixture");
const root = document.querySelector<HTMLElement>("#root")!;
createRoot(root).render(target === "media" ? <MediaFixture /> : target === "browser" ? <BrowserFixture />
  : target === "pixel" ? <PixelFixture /> : <section className="settings-standard" data-settings-page="beichen"
    style={{ maxWidth: 760, marginInline: 12, paddingBlock: 16 }}><Live2dPanel personId={"b".repeat(64)} full /></section>);
