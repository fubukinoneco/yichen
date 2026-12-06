import { observeStartupRead, type StartupReadObserver } from "./startup-progress.js";

export type WorkspaceStartupList = Readonly<{
  active_workspace_id?: string | null;
  entries: ReadonlyArray<
    Readonly<{
      workspace_id: string;
      is_current: boolean;
    }>
  >;
}>;

export type WorkspaceStartupPage = Readonly<{
  workspace_id: string;
  kind: string;
}>;

export type PrivateSystemReadStage =
  | "identity_context"
  | "mode"
  | "visual_preferences"
  | "workspace_snapshot"
  | "workspace_page"
  | "layout";

const PRIVATE_READ_FAILURES = {
  identity_context: ["private.identity_context_read_failed", "身份上下文"],
  mode: ["private.mode_read_failed", "运行模式"],
  visual_preferences: ["private.visual_preferences_read_failed", "视觉设置"],
  workspace_snapshot: ["private.workspace_snapshot_read_failed", "工作区列表"],
  workspace_page: ["private.workspace_page_read_failed", "当前工作区"],
  layout: ["private.layout_read_failed", "工作区布局"],
} as const;

export class PrivateSystemReadError extends Error {
  readonly code: (typeof PRIVATE_READ_FAILURES)[PrivateSystemReadStage][0];

  constructor(readonly stage: PrivateSystemReadStage, cause?: unknown) {
    const [code] = PRIVATE_READ_FAILURES[stage];
    super(code, { cause });
    this.name = "PrivateSystemReadError";
    this.code = code;
  }
}

export async function readPrivateSystemStage<T>(
  stage: PrivateSystemReadStage,
  read: () => T | Promise<T>,
  observe?: StartupReadObserver,
): Promise<T> {
  try {
    return await (stage === "identity_context" || observe === undefined
      ? read()
      : observeStartupRead(stage, read, observe));
  } catch (cause) {
    if (
      cause instanceof PrivateSystemReadError ||
      cause instanceof WorkspaceProjectionExpiredError
    ) {
      throw cause;
    }
    throw new PrivateSystemReadError(stage, cause);
  }
}

export function privateSystemReadErrorMessage(cause: unknown): string {
  if (cause instanceof PrivateSystemReadError) {
    const [, label] = PRIVATE_READ_FAILURES[cause.stage];
    return `身份已验证，但${label}读取失败。请重试；若持续失败，请保留数据并提供错误码：${cause.code}`;
  }
  return "身份已验证，但本机工作区初始化失败。请重试并保留现有数据";
}

export class WorkspaceSwitchRecoveryError extends Error {
  constructor() {
    super("workspace switch committed but projection recovery failed");
    this.name = "WorkspaceSwitchRecoveryError";
  }
}

export class WorkspaceProjectionExpiredError extends Error {
  constructor() {
    super("workspace operation belongs to an expired authenticated scope");
    this.name = "WorkspaceProjectionExpiredError";
  }
}

function assertCurrent(isCurrent?: () => boolean): void {
  if (isCurrent?.() === false) throw new WorkspaceProjectionExpiredError();
}

export async function loadWorkspaceScopedLayout<
  Workspaces extends WorkspaceStartupList,
  Page extends WorkspaceStartupPage,
  Layout,
>(ports: {
  listWorkspaces: () => Promise<Workspaces>;
  loadWorkspacePage: (workspaceId: string) => Promise<Page>;
  layoutIdForWorkspace: (workspaceId: string, localPersonal: boolean) => string;
  loadLayout: (layoutId: string) => Promise<Layout>;
  isCurrent?: () => boolean;
  observeStartup?: StartupReadObserver;
}): Promise<{
  workspaces: Workspaces;
  workspacePage: Page;
  layout: Layout;
}> {
  const readActiveWorkspace = async () => {
    assertCurrent(ports.isCurrent);
    const workspaces = await ports.listWorkspaces();
    assertCurrent(ports.isCurrent);
    const activeWorkspaceId =
      workspaces.active_workspace_id ??
      workspaces.entries.find((entry) => entry.is_current)?.workspace_id;
    if (activeWorkspaceId === undefined) {
      throw new Error("workspace active entry missing");
    }
    return [workspaces, activeWorkspaceId] as const;
  };
  const [workspaces, activeWorkspaceId] = ports.observeStartup === undefined
    ? await readActiveWorkspace()
    : await readPrivateSystemStage("workspace_snapshot", readActiveWorkspace, ports.observeStartup);
  return loadProjection(workspaces, activeWorkspaceId, ports);
}

export async function switchWorkspaceProjection<
  Workspaces extends WorkspaceStartupList,
  Page extends WorkspaceStartupPage,
  Layout,
>(ports: {
  currentWorkspaceId: string;
  targetWorkspaceId: string;
  switchWorkspace: (workspaceId: string) => Promise<Workspaces>;
  listWorkspaces: () => Promise<Workspaces>;
  loadWorkspacePage: (workspaceId: string) => Promise<Page>;
  layoutIdForWorkspace: (workspaceId: string, localPersonal: boolean) => string;
  loadLayout: (layoutId: string) => Promise<Layout>;
  isCurrent?: () => boolean;
}): Promise<{
  status: "switched" | "rolled_back" | "reconciled";
  workspaces: Workspaces;
  workspacePage: Page;
  layout: Layout;
}> {
  let targetCommitted = false;
  try {
    assertCurrent(ports.isCurrent);
    const workspaces = await ports.switchWorkspace(ports.targetWorkspaceId);
    assertCurrent(ports.isCurrent);
    targetCommitted = true;
    return {
      status: "switched",
      ...(await loadProjection(workspaces, ports.targetWorkspaceId, ports)),
    };
  } catch (error) {
    assertCurrent(ports.isCurrent);
    if (!targetCommitted) throw error;
  }

  try {
    assertCurrent(ports.isCurrent);
    const workspaces = await ports.switchWorkspace(ports.currentWorkspaceId);
    assertCurrent(ports.isCurrent);
    return {
      status: "rolled_back",
      ...(await loadProjection(workspaces, ports.currentWorkspaceId, ports)),
    };
  } catch {
    assertCurrent(ports.isCurrent);
    try {
      return {
        status: "reconciled",
        ...(await loadWorkspaceScopedLayout({
          listWorkspaces: ports.listWorkspaces,
          loadWorkspacePage: ports.loadWorkspacePage,
          layoutIdForWorkspace: ports.layoutIdForWorkspace,
          loadLayout: ports.loadLayout,
          ...(ports.isCurrent ? { isCurrent: ports.isCurrent } : {}),
        })),
      };
    } catch {
      assertCurrent(ports.isCurrent);
      throw new WorkspaceSwitchRecoveryError();
    }
  }
}

async function loadProjection<
  Workspaces extends WorkspaceStartupList,
  Page extends WorkspaceStartupPage,
  Layout,
>(
  workspaces: Workspaces,
  workspaceId: string,
  ports: {
    loadWorkspacePage: (workspaceId: string) => Promise<Page>;
    layoutIdForWorkspace: (
      workspaceId: string,
      localPersonal: boolean,
    ) => string;
    loadLayout: (layoutId: string) => Promise<Layout>;
    isCurrent?: () => boolean;
  },
): Promise<{
  workspaces: Workspaces;
  workspacePage: Page;
  layout: Layout;
}> {
  assertCurrent(ports.isCurrent);
  const workspacePage = await ports.loadWorkspacePage(workspaceId);
  assertCurrent(ports.isCurrent);
  const layout = await ports.loadLayout(
    ports.layoutIdForWorkspace(
      workspacePage.workspace_id,
      workspacePage.kind === "local_personal",
    ),
  );
  assertCurrent(ports.isCurrent);
  return { workspaces, workspacePage, layout };
}
