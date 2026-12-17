import { useState } from "react";
import { createRoot } from "react-dom/client";
import {
  type BackgroundStartupObservation,
  foregroundStartupStages,
  startupProgressRows,
} from "../../src/app/startup-progress.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { DesktopStartupStatusView } from "../../src/ui/desktop-startup-status.js";
import { SystemErrorPage, SystemLoadingPage } from "../../src/ui/system-pages.js";

const variant = new URLSearchParams(location.search).get("state");

function Fixture() {
  useApplicationStyleSheet();
  const [retried, setRetried] = useState(false);
  const [startupComplete, setStartupComplete] = useState(false);
  if (variant?.startsWith("background")) {
    const failed = variant === "background-failed";
    const repair = variant === "background-repair";
    const configurationOnly = variant === "background-configuration-only";
    const observation: BackgroundStartupObservation = {
      snapshot: {
        generation: 1,
        stages: {
          postgres: "ready",
          server_listener: "not_applicable",
          workspace_services: "ready",
          beichen: repair ? "repair" : "ready",
          workbench: failed ? "failed" : repair || startupComplete ? "ready"
            : configurationOnly ? "configuration_only" : "loading",
          personal_listener: "not_applicable",
        },
      },
      tracking: true,
      delayed: false,
    };
    return (
      <main className="authenticated-shell ui-next desktop-ui-v2" style={{ minWidth: 0 }}>
        <div className="desktop-system">
          <div className="desktop-underlay">
            <header className="next-topbar"><strong>易辰桌面</strong></header>
            <section className="desktop-work-area">
              <div className="desktop-stage">
                <button type="button" style={{ position: "absolute", inset: "auto auto 16px 12px" }}
                  onClick={() => setRetried(true)}>
                  {retried ? "工作区已打开" : "打开工作区"}
                </button>
              </div>
            </section>
            <DesktopStartupStatusView observation={observation}
              openModelSettings={() => {}}
              refresh={() => { if (variant === "background-completion" || configurationOnly) setStartupComplete(true); }} />
          </div>
        </div>
      </main>
    );
  }
  const failed = variant === "foreground-failed" && !retried;
  const rows = startupProgressRows(foregroundStartupStages, (stage) => {
    switch (stage) {
      case "desktop_core":
      case "identity":
      case "runtime_events":
      case "mode":
      case "workspace_snapshot":
        return "ready";
      case "workspace_page":
        return failed ? "failed" : "loading";
      default:
        return "pending";
    }
  });
  return (
    <main className="system-shell">
      <header className="bootstrap-header"><strong>易辰</strong></header>
      {failed
        ? <SystemErrorPage message="当前工作区读取失败" onRetry={() => setRetried(true)} progress={rows} />
        : <SystemLoadingPage title="正在打开个人系统" detail="正在装载当前身份的运行模式与本机设置" progress={rows} />}
    </main>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
