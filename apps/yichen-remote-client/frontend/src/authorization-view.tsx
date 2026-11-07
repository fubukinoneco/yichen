import { useEffect, useMemo } from "react";
import { ServerAuthorizationPanel } from "../../../yichen-desktop-ui/src/components/server/server-authorization-panel.js";
import { createAuthorizationPort } from "./authorization-port.js";
import type { Selection } from "./native.js";

export function AuthorizationView({ selection }: { selection: Selection }) {
  const runtime = useMemo(() => createAuthorizationPort(selection),
    [selection.scope_epoch, selection.workspace_id, selection.source_revision]);
  useEffect(() => () => { runtime.dispose(); }, [runtime]);
  return <ServerAuthorizationPanel runtime={runtime} />;
}
