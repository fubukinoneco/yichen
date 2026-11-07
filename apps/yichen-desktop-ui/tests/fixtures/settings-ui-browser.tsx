import { useState } from "react";
import { createRoot } from "react-dom/client";
import { BeichenSettingsPanel } from "../../src/components/settings/beichen/settings-panel.js";
import { beichenRuntime } from "../../src/platform/beichen-runtime.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";

beichenRuntime.runtimeStatus = async () => ({
  phase: "normal_ready",
  person_id: "settings-fixture",
  identity_epoch: 1,
  worker_generation: 1,
  worker_mode: "normal",
  diagnostic_code: null,
  incident: null,
  retryable: false,
});
beichenRuntime.restart = async () => {
  throw new Error("beichen.restart_failed");
};
const loadFrontend = async () =>
  `${location.origin}/native/hub?v3=persona-main#access_token=fixture`;

function SettingsFixture() {
  const [target, setTarget] = useState<HTMLDivElement | null>(null);
  const [beichen, setBeichen] = useState(true);
  return (
    <main style={{ height: "100vh" }}>
      <section className="settings-content">
        <nav className="settings-tabs" aria-label="设置分区">
          <button
            type="button"
            aria-current={!beichen ? "page" : undefined}
            onClick={() => setBeichen(false)}
          >
            易辰框架
          </button>
          <button
            type="button"
            aria-current={beichen ? "page" : undefined}
            onClick={() => setBeichen(true)}
          >
            北辰中枢
          </button>
          <div className="settings-tab-tools" ref={setTarget} />
        </nav>
        {beichen ? (
          <BeichenSettingsPanel
            personId="settings-fixture"
            personalWorkspaceId="11111111111111111111111111111111"
            loadFrontend={loadFrontend}
            onRefreshAppearance={() => {}}
            toolbarTarget={target}
          />
        ) : (
          <div className="settings-framework-shell">
            <nav className="framework-settings-nav">
              <header>
                <strong>易辰框架</strong>
                <span>本机能力与使用偏好</span>
              </header>
              {["常规", "外观与交互", "工作台"].map((label) => (
                <button key={label} type="button">
                  <span aria-hidden="true">+</span>
                  <span>
                    <strong>{label}</strong>
                    <small>本机设置</small>
                  </span>
                </button>
              ))}
            </nav>
            <div className="framework-settings-page">
              <header className="framework-settings-page-header">
                <h2>常规</h2>
              </header>
            </div>
          </div>
        )}
      </section>
    </main>
  );
}

createRoot(document.getElementById("root")!).render(<SettingsFixture />);
