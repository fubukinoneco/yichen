import type {
  WorkspacePageDeclaration,
  WorkspacePageRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client";

const WORKSPACE_PAGE_COMMAND = "workspace.page";

export interface WorkspacePageRuntimePort {
  get(workspaceId: string): Promise<WorkspacePageDeclaration>;
}

export const workspacePageRuntime: WorkspacePageRuntimePort = {
  get(workspaceId) {
    return invokeDesktopCommand<WorkspacePageRequest, WorkspacePageDeclaration>(
      "workspace_page",
      WORKSPACE_PAGE_COMMAND,
      { workspace_id: workspaceId },
    );
  },
};
