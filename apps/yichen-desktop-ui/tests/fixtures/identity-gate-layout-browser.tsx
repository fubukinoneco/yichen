import { createRoot } from "react-dom/client";

import type { IdentityAuthStatus } from "../../../../.tmp/yichen-contracts/index.js";
import {
  AuthAnnouncementRail,
  authAnnouncements,
  IdentityGate,
  SystemHeader,
} from "../../src/App.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { DesktopRuntimeError } from "../../src/platform/ipc-client.js";

const parameters = new URLSearchParams(window.location.search);
const backup = parameters.get("backup") === "1";
const firstRegistration = !backup && parameters.get("first") !== "0";
const identity = {
  person_id: "synthetic-layout-person",
  account_name: "synthetic-layout-account",
  display_name: "Synthetic Layout",
  package_path: backup
    ? `C:\\synthetic-layout-only\\${"long-unbroken-folder-name".repeat(6)}\\测试身份.yid`
    : "synthetic/layout-only.yid",
  device_name: "Synthetic Device",
};
const status: IdentityAuthStatus = {
  phase: backup ? "backup_confirmation_required" : "locked",
  setup_state: firstRegistration ? "first_registration_required" : "ready",
  identity_count: firstRegistration ? 0 : 1,
  default_identity: firstRegistration ? null : identity,
  identities: firstRegistration ? [] : [identity],
  session_kind: null,
  person_id: null,
  display_name: null,
  device_id: null,
  personal_workspace_id: null,
};

const calls = { create: 0, import: 0, login: 0, selectPackage: 0, recover: 0, backup: 0 };
Object.assign(window, { identityLayoutFixture: { calls } });

function rejectSyntheticOperation(): never {
  throw new DesktopRuntimeError(
    parameters.get("failure") ?? "identity.package_authentication_failed",
    "Synthetic layout fixture; no native operation was invoked",
  );
}

function IdentityLayoutFixture() {
  useApplicationStyleSheet();
  return (
    <main className="auth-shell auth-ui-v2" data-private-systems-loaded="false">
      <SystemHeader onExit={() => {}} exitBusy={false} />
      <AuthAnnouncementRail announcements={authAnnouncements} />
      <IdentityGate
        status={status}
        disabled={false}
        onAuthenticated={() => {
          throw new Error("layout fixture must stay locked");
        }}
        createIdentity={async () => {
          calls.create += 1;
          return rejectSyntheticOperation();
        }}
        importIdentity={async () => {
          calls.import += 1;
          return rejectSyntheticOperation();
        }}
        loginIdentity={async () => {
          calls.login += 1;
          return rejectSyntheticOperation();
        }}
        recoverInitialization={async () => {
          calls.recover += 1;
          return { status: "unavailable" };
        }}
        confirmBackup={async () => {
          calls.backup += 1;
          throw new DesktopRuntimeError(
            "identity.package_storage_unavailable",
            "Synthetic layout fixture; no backup status was changed",
          );
        }}
        selectFormalPackage={async () => {
          calls.selectPackage += 1;
          return "C:\\synthetic-layout-only\\formal-identity.yid";
        }}
      />
      <footer className="auth-runtime-status">桌面运行时正在初始化</footer>
    </main>
  );
}

const root = document.getElementById("root");
if (root === null) throw new Error("missing layout fixture root");
createRoot(root).render(<IdentityLayoutFixture />);
