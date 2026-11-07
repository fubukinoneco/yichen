import type { WorkspacePageDeclaration } from "../../../../.tmp/yichen-contracts/index.js";

type BeichenWorkspacePage = Pick<
  WorkspacePageDeclaration,
  "kind" | "workspace_id"
>;

export function personalBeichenWorkspaceId(
  page: BeichenWorkspacePage,
  enabled: boolean,
): string | null {
  return enabled && page.kind === "local_personal" ? page.workspace_id : null;
}
