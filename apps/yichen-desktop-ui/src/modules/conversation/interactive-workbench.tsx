import { Bot, CalendarClock, ChevronDown, ChevronRight, CircleHelp, Clock3, ExternalLink, Folder, FolderOpen, FolderPlus, Globe, LoaderCircle, MessageCircle, PanelRight, Pencil, Pin, Plus, Puzzle, RefreshCw, Settings2, ShieldCheck, SquarePen, X } from "lucide-react";
import { createContext, type CSSProperties, type KeyboardEvent, type MouseEvent, type ReactNode, type RefObject, useCallback, useContext, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { ConversationTargets } from "../../ai/conversation-targets.js";
import { ChatBrowserWorkspace, type ConversationBrowserRender, type ConversationLinkOpen } from "../../components/browser/chat-browser-workspace.js";
import { canAutoRevealChatDocument, ChatLocalDocument, type ChatDocumentController } from "../../components/browser/chat-local-document.js";
import { fullApprovalHostCommandNotice, permissionModeLabels } from "../../components/settings/llm-workbench/shared.js";
import type { ChatDocumentTarget } from "../../platform/chat-browser-runtime.js";
import { hasNativeBrowserRuntime } from "../../platform/browser-runtime.js";
import { actOnWorkbenchAttachment } from "../../platform/conversation-desktop-targets.js";
import { conversationSessionKey } from "../../platform/conversation-session-runtime.js";
import type { InteractiveAttachmentRuntime } from "../../platform/interactive-attachment-runtime.js";
import type { SidebarDisposition, SidebarTarget } from "../../platform/interactive-presentation-runtime.js";
import type { InteractiveVoiceRuntime } from "../../platform/interactive-voice-runtime.js";
import { projectPluginArchiveRuntime, type ProjectPluginArchiveRuntime } from "../../platform/project-plugin-archive-runtime.js";
import { interactiveScheduleRuntime, type InteractiveScheduleRuntime } from "../../platform/interactive-schedule-runtime.js";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import {
  INTERACTIVE_TITLE_LIMIT, interactiveConversationRuntime, interactivePermissionModes, interactiveProjectDirectoryLimit, interactiveScopeOf, validInteractiveTitle,
  type InteractiveConversationRuntime, type InteractiveDirectoryOperation, type InteractivePermissionMode, type InteractiveProject,
  type InteractiveProjectCommand, type InteractiveProjectDirectorySelection,
  type InteractiveSession as Session, type InteractiveSessionCommand, type InteractiveSummaryBoundary,
} from "../../platform/interactive-conversation-runtime.js";
import { LocalConfirmationForm, LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import { ContextMenuLayer, type ContextMenuCommand } from "../../ui/context-menu-layer.js";
import { workbenchBranchBookmarks, workbenchPresentationStorage, type ConversationInspectorPresentation, type WorkbenchBranchBookmark } from "../../platform/workbench-presentation-storage.js";
import { ConversationInspector, useConversationInspector, type ConversationInspectorRequest, type ConversationInspectorView } from "./conversation-inspector.js";
import { ConversationLocalFiles } from "./conversation-local-files.js";
import { InteractiveAgentActivity, interactiveAgentToolRef, useInteractiveAgentActivity } from "./interactive-agents.js";
import { InteractiveAttachmentFiles } from "./interactive-attachment-files.js";
import { InteractiveBackups } from "./interactive-backups.js";
import { branchNavigation, BranchPicker } from "./interactive-branch-picker.js";
import { resolveWorkbenchModel, type ConversationModelChoice } from "./conversation-model-picker.js";
import { InteractiveConversationComposer, type InteractiveConversationInput } from "./interactive-conversation-composer.js";
import { interactiveProjectTree } from "./interactive-directory.js";
import type { InteractiveInspectorProjection } from "./interactive-inspector-projection.js";
import { interactiveMessageTextError } from "./interactive-message-input.js";
import { useInteractiveModelCatalog } from "./use-interactive-model-catalog.js";
import { useInteractivePresentation } from "./use-interactive-presentation.js";
import { useInteractiveSessionSidebar } from "./use-interactive-session-sidebar.js";
import { InteractivePluginPanel, pageUnavailableReason, useInteractivePlugins, type InteractivePluginController, type LocalProjectPluginManagement } from "./interactive-plugins.js";
import { ProjectPluginDialog, ProjectPluginOperationScope, ProjectPluginPage, ProjectPluginRecovery, projectPluginCommand,
  useProjectPluginOperationScope, useProjectPlugins, type ProjectPluginAction, type ProjectPluginController,
  type ProjectPluginLanding } from "./interactive-project-plugins.js";
import { ProjectPluginArchiveDialog, useProjectPluginArchives, type ProjectPluginArchiveController } from "./project-plugin-archive.js";
import { ProjectPluginCreate } from "./project-plugin-create.js";
import { InteractiveProjectUsagePanel } from "./interactive-project-usage.js";
import { InteractiveSchedulesPage, InteractiveSchedulesStyles, useInteractiveSchedules, type InteractiveScheduleController } from "./interactive-schedules.js";
import { InteractiveSession } from "./interactive-session.js";
import { privateComposerPort } from "./private-composer.js";
import { createInteractiveSessionState, interactiveErrorCode, interactiveMutationRefusalReason, type InteractiveSessionState } from "./interactive-session-state.js";
import { InteractiveTimeline } from "./interactive-timeline.js";
import { InteractiveUsageSummary } from "./interactive-usage-summary.js";

type Directory = Readonly<{
  projects: readonly InteractiveProject[]; sessions: readonly Session[]; projectsNext: string | null; sessionsNext: string | null;
  loading: boolean; error: string | null;
}>;
type Dialog = Readonly<
  { kind: "project-create"; parent?: InteractiveProject } | { kind: "project-rename" | "project-delete"; project: InteractiveProject }
  | { kind: "project-folders"; project: InteractiveProject; resumePluginConversion?: true }
  | { kind: "session-create"; project: InteractiveProject | null } | { kind: "session-rename" | "session-delete" | "session-policy"; session: Session }
>;
type Operation = InteractiveDirectoryOperation;
type DirectoryRead = "projects" | "sessions" | "preserve";
type ProjectFolderUpdate = Extract<InteractiveProjectCommand, { action: "directory.update" }>["request"];
type DirectorySelection = Extract<InteractiveProjectDirectorySelection, { status: "selected" }>;
type SessionCreate = Extract<InteractiveSessionCommand, { action: "create" }>;
type SessionBranch = Extract<InteractiveSessionCommand, { action: "branch" }>;
type ComposeTarget = Readonly<{ key: number; project: InteractiveProject | null }>;
type ComposeMessage = Readonly<{ text: string; choice: ConversationModelChoice; modelRef: string }>;
type SubmittedCompose = ComposeMessage & Readonly<{ target: ComposeTarget; isCurrent: () => boolean }>;
type DirectoryOwner = Readonly<{ workspaceId: string | null; presentationOwnerId: string | null; runtime: InteractiveConversationRuntime }>;
type DirectoryReferenceScope = DirectoryOwner & Readonly<{ active: boolean }>;
type DirectoryTarget = Readonly<{ projectId: string; conversationId?: string; parentProjectId?: string | null }>;
type ManagementOperation = Readonly<
  { project: Exclude<InteractiveProjectCommand, { action: "create" }> } |
  { session: Exclude<InteractiveSessionCommand, { action: "create" | "branch" }> }
>;
type ManagementCheck = "checking" | "unchanged" | "changed" | "unavailable";
type ManagementLock = Readonly<{
  owner: DirectoryOwner; target: DirectoryTarget; operation: ManagementOperation; title: string; ownerEpoch?: number;
  check?: Readonly<{ scope: DirectoryReferenceScope; status: ManagementCheck }>;
}>;
type ManagementNotice = Readonly<{
  key: string; text: string; checking: boolean; canRelease: boolean; check: () => void; release: () => void;
}>;
type ManagementDirectoryRead = Readonly<{ directory: Directory; generation: number; targets: ReadonlySet<ManagementOperation> }>;
const emptyDirectory: Directory = { projects: [], sessions: [], projectsNext: null, sessionsNext: null, loading: false, error: null };
const homeCompose: ComposeTarget = { key: 0, project: null };
const sessionKey = (session: Session) => `${session.project_id}/${session.session.conversation_id}/${session.owner_epoch}`;

function sameDirectoryOwner(left: DirectoryOwner, right: DirectoryOwner) {
  return left.workspaceId === right.workspaceId && left.presentationOwnerId === right.presentationOwnerId && left.runtime === right.runtime;
}

function projectTarget(project: InteractiveProject | null | undefined): DirectoryTarget | null {
  return project == null ? null : { projectId: project.project_id, parentProjectId: project.parent_project_id };
}

function sessionTarget(session: Session): DirectoryTarget {
  return { projectId: session.project_id, conversationId: session.session.conversation_id,
    ...(session.logical_project ? { parentProjectId: null } : {}) };
}

function dialogTarget(dialog: Dialog): DirectoryTarget | null {
  if (dialog.kind === "project-create") return projectTarget(dialog.parent);
  if ("project" in dialog) return projectTarget(dialog.project);
  return sessionTarget(dialog.session);
}

function directoryOperationTarget(operation: Operation): DirectoryTarget | null {
  if ("project" in operation) {
    const command = operation.project;
    const projectId = command.action === "create" ? command.request.parent_project_id : command.request.project_id;
    return projectId == null ? null : { projectId };
  }
  const command = operation.session;
  if (command.action === "branch") return { projectId: command.request.source.project_id, conversationId: command.request.source.conversation_id };
  if (command.action === "create") return command.request.project_id === null ? null : { projectId: command.request.project_id };
  return { projectId: command.request.project_id, conversationId: command.request.conversation_id };
}

function isManagementOperation(operation: Operation): operation is ManagementOperation {
  return "project" in operation ? operation.project.action !== "create" : operation.session.action !== "create" && operation.session.action !== "branch";
}

function observedManagementTarget(directory: Directory, target: DirectoryTarget, more?: DirectoryRead) {
  if (target.conversationId === undefined) {
    if (more === "sessions") return undefined;
    return directory.projects.find((project) => project.project_id === target.projectId) ??
      (directory.projectsNext === null ? null : undefined);
  }
  if (more === "projects") return undefined;
  const session = directory.sessions.find((row) => row.project_id === target.projectId && row.session.conversation_id === target.conversationId);
  return session?.state === "closed" ? null : session ?? (directory.sessionsNext === null ? null : undefined);
}

function managementTargetUnchanged(lock: ManagementLock, value: InteractiveProject | Session) {
  if ("project" in lock.operation && !("session" in value)) {
    const action = lock.operation.project.action;
    const allowed = action === "rename" ? value.capabilities.rename : action === "delete" ? value.capabilities.delete : value.capabilities.set_directories;
    return allowed === true && value.project_plugin_pending !== true && value.revision === lock.operation.project.request.expected_revision;
  }
  if ("session" in lock.operation && "session" in value) {
    const allowed = lock.operation.session.action === "delete" ? value.capabilities.close : value.capabilities.rename;
    return allowed && value.state === "open" && value.owner_epoch === lock.ownerEpoch && value.revision === lock.operation.session.request.expected_revision;
  }
  return false;
}

type Workspace = Readonly<{
  active: boolean;
  composeVisible: boolean;
  workspaceId: string | null;
  presentationOwnerId: string | null;
  directory: Directory;
  selected: Session | null;
  select: (session: Session) => void;
  folderInfoProjectId: string | null;
  compose: ComposeTarget;
  openCompose: (project: InteractiveProject | null) => void;
  sendCompose: (input: ComposeMessage) => void;
  edit: (dialog: Dialog) => void;
  runtime: InteractiveConversationRuntime;
  sessionState: (session: Session) => InteractiveSessionState;
  refresh: (more?: DirectoryRead) => Promise<void>;
  locked: boolean;
  creating: boolean;
  unknown: boolean;
  reconcile: () => void;
  managementLocked: (target: DirectoryTarget | null, affectsChildren?: boolean) => boolean;
  resolveManagementAncestry: (target: DirectoryTarget) => void;
  managementNotices: readonly ManagementNotice[];
  operationError: string | null;
  collapsedProjects: ReadonlySet<string>;
  toggleProject: (projectId: string) => void;
  renderBrowser: ConversationBrowserRender | null;
  openLink: ConversationLinkOpen | null;
  selectLinkedSession: (link: string) => Promise<void>;
  documents: ChatDocumentController | null;
  attachmentRuntime: InteractiveAttachmentRuntime | null;
  voiceRuntime: InteractiveVoiceRuntime | null;
  nativeFilesAvailable: boolean;
  surfaceBlocked: boolean;
  siblingCreated: (session: Session, sequence: number) => void;
  branch: (session: Session, boundary: InteractiveSummaryBoundary) => void;
  branchLinks: readonly WorkbenchBranchBookmark[];
  selectBranch: (target: Session) => void;
  branchRead: "reading" | "unavailable" | null;
  branchPending: boolean;
  branchDisabledReason: string | undefined;
  branchNotice: Readonly<{ error: string; unknown: boolean; busy: boolean; retry: () => void }> | null;
  plugins: InteractivePluginController;
  projectPlugins: ProjectPluginController;
  projectManagement: LocalProjectPluginManagement | undefined;
  projectArchives: ProjectPluginArchiveController;
  exportProjectPlugin: (project: InteractiveProject) => void;
  editProjectPlugin: (project: InteractiveProject, action: ProjectPluginAction) => void;
  openProjectPlugin: (project: InteractiveProject, landing?: ProjectPluginLanding) => void;
  locateProjectPluginFolders: (project: InteractiveProject) => boolean;
  schedules: InteractiveScheduleController;
  scheduleDirectory: Directory;
}>;
const WorkspaceContext = createContext<Workspace | null>(null);
export function useProjectPluginFolderNavigation(runtime: InteractiveConversationRuntime) {
  const workspace = useContext(WorkspaceContext);
  return workspace?.runtime === runtime ? workspace.locateProjectPluginFolders : undefined;
}
export function useLocalWorkbenchSessionHost(workspaceId: string) {
  const workspace = useContext(WorkspaceContext);
  // A private surface owns its own session and activation, not the directory's selection.
  if (workspace === null || workspace.workspaceId !== workspaceId || workspace.presentationOwnerId === null ||
      workspace.runtime !== interactiveConversationRuntime) return null;
  return { personId: workspace.presentationOwnerId, attachmentRuntime: workspace.attachmentRuntime,
    voiceRuntime: workspace.voiceRuntime, openLink: workspace.openLink, renderBrowser: workspace.renderBrowser } as const;
}
const SidebarContext = createContext<ReturnType<typeof useInteractiveSessionSidebar>>({
  pinnedSessions: [], activeSessions: [], activeProjects: [], keys: new Set(), activity: new Map(),
  catalogGeneration: null, available: false, full: false, saveError: false, setPinned() {},
});

type ProviderProps = Readonly<{
  active: boolean; workspaceId: string | null; children: ReactNode; runtime?: InteractiveConversationRuntime; nativeBrowserAvailable?: boolean;
  presentationOwnerId?: string | null;
  composeVisible?: boolean;
  backgroundActivityAvailable?: boolean;
  attachmentRuntime?: InteractiveAttachmentRuntime;
  voiceRuntime?: InteractiveVoiceRuntime;
  nativeFilesAvailable?: boolean;
  scheduleRuntime?: InteractiveScheduleRuntime | undefined;
  archiveRuntime?: ProjectPluginArchiveRuntime;
}>;
export function InteractiveConversationProvider({ nativeBrowserAvailable = false, ...props }: ProviderProps) {
  const runtime = props.runtime ?? interactiveConversationRuntime;
  // An explicit undefined disables schedules, including on the canonical runtime.
  const scheduleRuntime = Object.prototype.hasOwnProperty.call(props, "scheduleRuntime") ? props.scheduleRuntime
    : runtime === interactiveConversationRuntime ? interactiveScheduleRuntime : undefined;
  return <ChatBrowserWorkspace enabled={nativeBrowserAvailable}>{({ renderBrowser, documents, openLink }) =>
    <InteractiveConversationDirectory {...props} runtime={runtime} scheduleRuntime={scheduleRuntime} documents={documents}
      openLink={openLink} renderBrowser={nativeBrowserAvailable ? renderBrowser : null} />
  }</ChatBrowserWorkspace>;
}

function InteractiveConversationDirectory({ active, composeVisible = true, backgroundActivityAvailable = false, workspaceId, presentationOwnerId = null, children, runtime = interactiveConversationRuntime, scheduleRuntime, renderBrowser, openLink, documents, attachmentRuntime, voiceRuntime, nativeFilesAvailable = false, archiveRuntime }: ProviderProps &
  Readonly<{ renderBrowser: ConversationBrowserRender | null; openLink: ConversationLinkOpen | null; documents: ChatDocumentController | null }>) {
  const [directory, setDirectory] = useState(emptyDirectory);
  const directoryRecovery = useRef<(() => void) | null>(null);
  const sidebar = useInteractiveSessionSidebar(runtime.readSessionSidebar, backgroundActivityAvailable || active && composeVisible,
    presentationOwnerId, workspaceId, directory.sessions, directoryRecovery);
  const [selected, setSelected] = useState<Session | null>(null);
  const [compose, setCompose] = useState(homeCompose);
  const [busy, setBusy] = useState(false);
  const owner = useMemo<DirectoryOwner>(() => ({ workspaceId, presentationOwnerId, runtime }), [workspaceId, presentationOwnerId, runtime]);
  const requestedPluginFolders = useRef<Readonly<{ owner: DirectoryOwner; id: string; pluginId: string }> | null>(null);
  const branchBook = useMemo(() => workbenchBranchBookmarks(owner.presentationOwnerId, owner.workspaceId), [owner]);
  const branchLinks = useSyncExternalStore(branchBook.subscribe, branchBook.snapshot, branchBook.snapshot);
  const [dialogState, setDialog] = useState<Readonly<{ owner: typeof owner; value: Dialog }> | null>(null);
  const dialog = dialogState?.owner === owner ? dialogState.value : null;
  const [folderInfo, setFolderInfo] = useState<Readonly<{ owner: typeof owner; projectId: string }> | null>(null);
  const [unconfirmed, setUnconfirmed] = useState<Readonly<{ owner: typeof owner; operation: Operation; first?: SubmittedCompose }> | null>(null);
  const unknown = unconfirmed?.owner === owner ? unconfirmed : null;
  const [managementLocks, setManagementLocks] = useState<readonly ManagementLock[]>([]);
  const currentManagementLocks = useRef(managementLocks);
  const observeManagementDirectory = useRef<(snapshot: ManagementDirectoryRead, more?: DirectoryRead) => void>(() => {});
  const [operationError, setOperationError] = useState<string | null>(null);
  const [branchOrigin, setBranchOrigin] = useState<Readonly<{ owner: typeof owner; key: string }> | null>(null);
  const localBranch = branchOrigin?.owner === owner && selected !== null && branchOrigin.key === sessionKey(selected);
  const [collapsedProjects, setCollapsedProjects] = useState<ReadonlySet<string>>(() => new Set());
  const [createProjectPluginFor, setCreateProjectPluginFor] = useState<object | null>(null);
  const plugins = useInteractivePlugins(runtime.plugins, active, workspaceId);
  const schedules = useInteractiveSchedules(scheduleRuntime, active, workspaceId, runtime);
  const referenceScope = useMemo<DirectoryReferenceScope>(() => ({ ...owner, active }), [owner, active]);
  const currentReferenceScope = useRef(referenceScope);
  currentReferenceScope.current = referenceScope;
  const currentOwner = useRef(owner);
  currentOwner.current = owner;
  const navigation = useRef(0);
  const visibleNavigation = navigation.current;
  const branchReadSequence = useRef(0);
  const [scheduleReferences, setScheduleReferences] = useState<Readonly<{ scope: typeof referenceScope; directory: Directory }> | null>(null);
  const readGeneration = useRef(0);
  const readPages = useRef({ projects: 1, sessions: 1 });
  const mounted = useRef(false);
  const readCurrent = useRef(directory);
  const available = useRef(active);
  const inFlight = useRef(false);
  const recoveryAllowed = useRef(false);
  const stores = useMemo(() => ({ current: new Map<string, InteractiveSessionState>() }), [presentationOwnerId, workspaceId, runtime]);
  const projectParents = useMemo(() => new Map<string, string | null>(), [owner]);
  const requestedProjectParents = useMemo(() => new Set<string>(), [referenceScope]);
  const [, updateProjectParents] = useState(0);
  const siblingEvents = useRef(new Map<string, number>());
  const deferredDirectoryRead = useRef(false);
  available.current = active;
  readCurrent.current = directory;

  const readDirectory = useCallback(async (more?: DirectoryRead, initial = false) => {
    if (!available.current || currentReferenceScope.current !== referenceScope) return;
    const before = readCurrent.current;
    const preserve = more === "preserve";
    if (preserve && (before.loading || inFlight.current)) return;
    if (more === "projects" && before.projectsNext === null || more === "sessions" && before.sessionsNext === null) return;
    directoryRecovery.current = null;
    const generation = ++readGeneration.current;
    const targets = new Set(currentManagementLocks.current.filter((lock) => sameDirectoryOwner(lock.owner, owner)).map((lock) => lock.operation));
    const current = () => mounted.current && available.current && currentReferenceScope.current === referenceScope &&
      generation === readGeneration.current && (!preserve || !inFlight.current);
    if (!preserve) setDirectory((value) => ({ ...value, loading: true, error: null }));
    try {
      const projectPage = async (cursor: string | null) => {
        const page = await runtime.listProjects(cursor);
        return { rows: page.projects, nextCursor: page.nextCursor };
      };
      const sessionPage = async (cursor: string | null) => {
        const page = await runtime.listSessions(cursor);
        return { rows: page.sessions, nextCursor: page.nextCursor };
      };
      const [projectResult, sessionResult] = await Promise.all([
        more === "sessions" ? null : directoryPrefix(projectPage, preserve ? readPages.current.projects : 1, more === "projects" ? before.projectsNext : null, current),
        more === "projects" ? null : directoryPrefix(sessionPage, preserve ? readPages.current.sessions : 1, more === "sessions" ? before.sessionsNext : null, current),
      ]);
      if (!current()) return;
      const projects = projectResult === null ? null : { projects: projectResult.rows, nextCursor: projectResult.nextCursor };
      const sessions = sessionResult === null ? null : { sessions: sessionResult.rows, nextCursor: sessionResult.nextCursor };
      if (workspaceId !== null && sessions?.sessions.some((entry) => entry.session.source_workspace_id !== workspaceId)) {
        throw new Error("llm.interactive.session_scope_mismatch");
      }
      const nextDirectory: Directory = {
        projects: projects === null ? before.projects : merged(before.projects, projects.projects, (entry) => entry.project_id, more === "projects"),
        sessions: sessions === null ? before.sessions : merged(before.sessions, sessions.sessions, (entry) => entry.session.conversation_id, more === "sessions"),
        projectsNext: projects === null ? before.projectsNext : projects.nextCursor,
        sessionsNext: sessions === null ? before.sessionsNext : sessions.nextCursor,
        loading: false, error: null,
      };
      setDirectory(nextDirectory);
      setScheduleReferences({ scope: referenceScope, directory: nextDirectory });
      for (const project of projects?.projects ?? []) projectParents.set(project.project_id, project.parent_project_id);
      if (projectResult !== null) readPages.current.projects = more === "projects" ? readPages.current.projects + 1 : projectResult.pages;
      if (sessionResult !== null) readPages.current.sessions = more === "sessions" ? readPages.current.sessions + 1 : sessionResult.pages;
      if (sessions !== null) setSelected((value) => value === null ? null : sessions.sessions.find((entry) =>
        entry.project_id === value.project_id && entry.session.conversation_id === value.session.conversation_id) ??
        (more === undefined && sessions.nextCursor === null ? null : value));
      const snapshot = { directory: nextDirectory, generation, targets };
      observeManagementDirectory.current(snapshot, more);
      return snapshot;
    } catch (cause) {
      if (preserve || !current()) return;
      const failedDirectory = { ...emptyDirectory, error: interactiveErrorCode(cause) };
      setDirectory(failedDirectory);
      setScheduleReferences({ scope: referenceScope, directory: failedDirectory });
      setSelected(null);
      if (initial && more === undefined && failedDirectory.error === "llm.workbench.not_ready" &&
        referenceScope.presentationOwnerId !== null && workspaceId !== null) {
        directoryRecovery.current = () => {
          if (!current() || !recoveryAllowed.current || inFlight.current || readCurrent.current.loading ||
            readCurrent.current.error !== "llm.workbench.not_ready") return;
          directoryRecovery.current = null;
          void latestRefresh.current();
        };
      }
    }
  }, [runtime, workspaceId, referenceScope, owner, projectParents]);
  const refresh = useCallback(async (more?: DirectoryRead, initial = false) => { await readDirectory(more, initial); }, [readDirectory]);
  const latestRefresh = useRef(refresh);
  latestRefresh.current = refresh;
  const projectPluginOperations = useProjectPluginOperationScope(runtime.projectPlugins, owner);
  const projectPlugins = useProjectPlugins(runtime.projectPlugins, active, owner, refresh, projectPluginOperations);
  const projectArchives = useProjectPluginArchives(active && runtime.projectPlugins !== undefined
    ? archiveRuntime ?? (runtime === interactiveConversationRuntime ? projectPluginArchiveRuntime : undefined)
    : undefined, referenceScope);
  const creatingProjectPlugin = active && createProjectPluginFor === referenceScope;
  const projectPluginBlocked = projectPlugins.busy || projectPlugins.unknown || projectPlugins.dialog !== null ||
    creatingProjectPlugin || projectArchives.busy || projectArchives.dialog !== null;
  const branchRouteKey = selected === null ? null : sessionKey(selected);
  const branchRouteReady = active && composeVisible && selected?.can_branch === true && !busy && unknown === null &&
    dialog === null && !projectPluginBlocked && !schedules.isOpen && plugins.view === null && projectPlugins.projectId === null;
  const branchRoute = useMemo(() => ({ owner, key: branchRouteKey, ready: branchRouteReady }), [owner, branchRouteKey, branchRouteReady]);
  const currentBranchRoute = useRef(branchRoute);
  currentBranchRoute.current = branchRoute;
  const linkRouteReady = active && composeVisible && workspaceId !== null && selected?.session.source_workspace_id === workspaceId &&
    dialog === null && !projectPluginBlocked && !schedules.isOpen && plugins.view === null && projectPlugins.projectId === null;
  const linkRoute = useMemo(() => ({ referenceScope, key: branchRouteKey, ready: linkRouteReady }), [referenceScope, branchRouteKey, linkRouteReady]);
  const currentLinkRoute = useRef(linkRoute);
  currentLinkRoute.current = linkRoute;
  const linkReadSequence = useRef(0);
  const [branchRead, setBranchRead] = useState<Readonly<{ route: typeof branchRoute; nav: number; state: "reading" | "unavailable" }> | null>(null);
  recoveryAllowed.current = active && composeVisible && !busy && unknown === null && !projectPluginBlocked;

  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useEffect(() => {
    if (active) void refresh(undefined, true);
    return () => { directoryRecovery.current = null; readGeneration.current += 1; };
  }, [active, refresh]);

  const siblingCreated = useCallback((session: Session, sequence: number) => {
    const key = sessionKey(session);
    if (!available.current || sequence <= (siblingEvents.current.get(key) ?? 0)) return;
    siblingEvents.current.set(key, sequence);
    if (inFlight.current) deferredDirectoryRead.current = true;
    else void refresh();
  }, [refresh]);

  function sessionState(session: Session) {
    const key = sessionKey(session);
    const existing = stores.current.get(key);
    if (existing !== undefined) return existing;
    const store = createInteractiveSessionState(runtime === interactiveConversationRuntime && presentationOwnerId !== null &&
      workspaceId !== null && session.session.source_workspace_id === workspaceId ?
      privateComposerPort({ person: presentationOwnerId, workspace: workspaceId, project: session.project_id,
        conversation: session.session.conversation_id, owner_epoch: session.owner_epoch }) : undefined);
    stores.current.set(key, store);
    return store;
  }

  const parentOf = useCallback((target: DirectoryTarget) => {
    if (target.parentProjectId !== undefined) return target.parentProjectId;
    return projectParents.has(target.projectId) ? projectParents.get(target.projectId) :
      sidebar.activeProjects.find((project) => project.project_id === target.projectId)?.parent_project_id;
  }, [projectParents, sidebar.activeProjects]);

  function managementLocked(target: DirectoryTarget | null, affectsChildren = false) {
    if (target === null) return false;
    const parent = parentOf(target);
    return currentManagementLocks.current.some((lock) => {
      if (!sameDirectoryOwner(lock.owner, owner)) return false;
      const held = lock.target;
      if (held.projectId === target.projectId) return held.conversationId === undefined || held.conversationId === target.conversationId || affectsChildren;
      const heldParent = parentOf(held);
      return held.conversationId === undefined && (parent === held.projectId || parent === undefined && heldParent === null) ||
        affectsChildren && (heldParent === target.projectId || heldParent === undefined && parent === null);
    });
  }

  const resolveManagementAncestry = useCallback((target: DirectoryTarget) => {
    if (!available.current || currentReferenceScope.current !== referenceScope || parentOf(target) !== undefined ||
      requestedProjectParents.has(target.projectId) || !currentManagementLocks.current.some((lock) => sameDirectoryOwner(lock.owner, owner) &&
        (lock.target.projectId === target.projectId || lock.target.conversationId === undefined && parentOf(lock.target) === null))) return;
    requestedProjectParents.add(target.projectId);
    const current = () => mounted.current && available.current && currentReferenceScope.current === referenceScope;
    void readManagementTarget(runtime, { projectId: target.projectId }, workspaceId, current).then((project) => {
      if (current() && project != null && !("session" in project)) {
        projectParents.set(project.project_id, project.parent_project_id);
        updateProjectParents((value) => value + 1);
      }
    }, () => { /* An incomplete ancestry read cannot establish an unrelated target. */ });
  }, [owner, parentOf, projectParents, referenceScope, requestedProjectParents, runtime, workspaceId]);

  useEffect(() => {
    if (selected !== null) resolveManagementAncestry(sessionTarget(selected));
    for (const lock of managementLocks) if (sameDirectoryOwner(lock.owner, owner)) resolveManagementAncestry(lock.target);
  }, [selected, managementLocks, owner, resolveManagementAncestry]);

  function replaceManagementLock(lock: ManagementLock, next?: ManagementLock) {
    if (!currentManagementLocks.current.includes(lock)) return false;
    const records = currentManagementLocks.current.flatMap((item) => item !== lock ? [item] : next === undefined ? [] : [next]);
    currentManagementLocks.current = records;
    setManagementLocks(records);
    return true;
  }

  function forgetProject(projectId: string) {
    const removed = new Set([projectId, ...[...projectParents].filter(([, parent]) => parent === projectId).map(([id]) => id),
      ...sidebar.activeProjects.filter((entry) => entry.parent_project_id === projectId).map((entry) => entry.project_id)]);
    setSelected((value) => value !== null && removed.has(value.project_id) ? null : value);
    setCompose((value) => value.project !== null && removed.has(value.project.project_id) ? homeCompose : value);
    setDirectory((value) => ({ ...value,
      projects: value.projects.filter((entry) => !removed.has(entry.project_id)),
      sessions: value.sessions.filter((entry) => !removed.has(entry.project_id)),
    }));
    for (const key of stores.current.keys()) if (removed.has(key.split("/", 1)[0] ?? "")) {
      stores.current.delete(key);
      siblingEvents.current.delete(key);
    }
  }

  function forgetSession(projectId: string, conversationId: string) {
    setSelected((value) => value?.project_id === projectId && value.session.conversation_id === conversationId ? null : value);
    setDirectory((value) => ({ ...value, sessions: value.sessions.filter((row) => row.project_id !== projectId || row.session.conversation_id !== conversationId) }));
    const prefix = projectId + "/" + conversationId + "/";
    for (const key of stores.current.keys()) if (key.startsWith(prefix)) {
      stores.current.delete(key);
      siblingEvents.current.delete(key);
    }
  }

  function settleManagementLock(lock: ManagementLock, gone: boolean) {
    if (!replaceManagementLock(lock) || !gone) return;
    const { projectId, conversationId } = lock.target;
    if (conversationId === undefined) forgetProject(projectId);
    else forgetSession(projectId, conversationId);
  }

  observeManagementDirectory.current = (snapshot, more) => {
    for (const lock of currentManagementLocks.current) {
      if (!sameDirectoryOwner(lock.owner, owner) || !snapshot.targets.has(lock.operation)) continue;
      const live = observedManagementTarget(snapshot.directory, lock.target, more);
      if (live === null) settleManagementLock(lock, true);
      else if (live !== undefined && lock.check?.scope === referenceScope && lock.check.status === "unchanged" && !managementTargetUnchanged(lock, live)) {
        replaceManagementLock(lock, { ...lock, check: { scope: referenceScope, status: "changed" } });
      }
    }
  };

  async function checkManagementLock(lock: ManagementLock, snapshot?: ManagementDirectoryRead) {
    if (!available.current || currentReferenceScope.current !== referenceScope || !sameDirectoryOwner(lock.owner, owner) ||
      lock.check?.scope === referenceScope && lock.check.status === "checking") return;
    const checking: ManagementLock = { ...lock, check: { scope: referenceScope, status: "checking" } };
    if (!replaceManagementLock(lock, checking)) return;
    const current = () => mounted.current && available.current && currentReferenceScope.current === referenceScope &&
      currentManagementLocks.current.includes(checking);
    const update = (status: ManagementCheck) => {
      if (current()) replaceManagementLock(checking, { ...lock, check: { scope: referenceScope, status } });
    };
    let receipt: Awaited<ReturnType<NonNullable<InteractiveConversationRuntime["readDirectoryReceipt"]>>> | undefined;
    try { receipt = await runtime.readDirectoryReceipt?.(lock.operation); } catch { /* A live view can still establish the target's status. */ }
    if (!current()) return;
    const observed = snapshot !== undefined && snapshot.generation === readGeneration.current && snapshot.targets.has(lock.operation) ?
      observedManagementTarget(snapshot.directory, lock.target) : undefined;
    if (receipt?.status === "committed" && receipt.project_id === lock.target.projectId && receipt.conversation_id === (lock.target.conversationId ?? null)) {
      settleManagementLock(checking, ("project" in lock.operation ? lock.operation.project : lock.operation.session).action === "delete");
      if (observed === undefined || observed !== null && managementTargetUnchanged(lock, observed)) {
        if (inFlight.current) deferredDirectoryRead.current = true;
        else if (!readCurrent.current.loading) void latestRefresh.current("preserve");
      }
      return;
    }
    try {
      const live = observed !== undefined ? observed : await readManagementTarget(runtime, lock.target, workspaceId, current);
      if (!current()) return;
      if (live === null) settleManagementLock(checking, true);
      else update(live === undefined ? "unavailable" : managementTargetUnchanged(lock, live) ? "unchanged" : "changed");
    } catch { update("unavailable"); }
  }

  async function refreshFromSidebar(more?: DirectoryRead) {
    const snapshot = await readDirectory(more);
    if (more !== undefined || currentReferenceScope.current !== referenceScope) return;
    await Promise.all(currentManagementLocks.current.filter((lock) => sameDirectoryOwner(lock.owner, owner))
      .map((lock) => checkManagementLock(lock, snapshot)));
  }

  function releaseManagementLock(lock: ManagementLock) {
    if (available.current && currentReferenceScope.current === referenceScope && sameDirectoryOwner(lock.owner, owner) &&
      !readCurrent.current.loading && readCurrent.current.error === null && lock.check?.scope === referenceScope && lock.check.status === "unchanged") {
      settleManagementLock(lock, false);
    }
  }

  function checkCreatedSession(session: Session, command: SessionCreate) {
    const projectId = command.request.project_id;
    if (session.state !== "open" || session.logical_project !== (projectId === null) ||
      (projectId !== null && session.project_id !== projectId) ||
      (workspaceId !== null && session.session.source_workspace_id !== workspaceId)) {
      throw new Error("llm.interactive.session_scope_mismatch");
    }
  }

  function checkBranchedSession(session: Session, command: SessionBranch) {
    const { source, project_id } = command.request;
    if (session.state !== "open" || session.session.conversation_id === source.conversation_id ||
      session.logical_project !== (project_id === null) || (workspaceId !== null && session.session.source_workspace_id !== workspaceId) ||
      (project_id === null ? session.project_id === source.project_id : session.project_id !== project_id || project_id !== source.project_id)) {
      throw new Error("llm.interactive.session_scope_mismatch");
    }
  }

  function rememberBranch(session: Session, command: SessionBranch) {
    checkBranchedSession(session, command);
    const { project_id, conversation_id, owner_epoch, ...point } = command.request.source;
    branchBook.remember({ source: { project_id, conversation_id, owner_epoch }, point,
      child: { ...interactiveScopeOf(session), owner_epoch: session.owner_epoch } });
  }

  function adoptCreatedSession(session: Session, first?: SubmittedCompose, recovered = false) {
    if (first !== undefined) {
      const store = sessionState(session);
      const before = store.read();
      if (before.text !== "" || before.pending !== null || before.attachments.items.length > 0 || before.attachments.pending !== null ||
        before.attachments.operationId !== null) throw new Error("llm.interactive.draft_conflict");
      const revision = before.revision + 1;
      store.update((current) => ({ ...current, text: first.text, revision, choice: first.choice,
        firstSend: !recovered && first.isCurrent() ? { modelRef: first.modelRef, draftRevision: revision, choice: first.choice, isCurrent: first.isCurrent } : null }));
    }
    setCompose((current) => first === undefined || current === first.target ? { key: current.key + 1, project: null } : current);
    if (first === undefined || recovered || first.isCurrent()) {
      setSelected(session);
      plugins.close();
      projectPlugins.close();
      schedules.close();
      if (!session.logical_project) {
        const parent = readCurrent.current.projects.find((entry) => entry.project_id === session.project_id)?.parent_project_id;
        expandProject(session.project_id, parent);
      }
    }
  }

  async function apply(operation: Operation, first?: SubmittedCompose) {
    const operationTarget = directoryOperationTarget(operation);
    const editingTarget = dialog === null ? null : dialogTarget(dialog);
    const target = operationTarget !== null && editingTarget !== null && editingTarget.projectId === operationTarget.projectId &&
      editingTarget.conversationId === operationTarget.conversationId ? editingTarget : operationTarget;
    if (!available.current || currentOwner.current !== owner || inFlight.current || unknown !== null && unknown.operation !== operation ||
      managementLocked(target, "project" in operation && operation.project.action === "delete")) return;
    const parent = target === null ? undefined : parentOf(target);
    const management = target !== null && dialog !== null && isManagementOperation(operation) ? {
      owner, target: parent === undefined ? target : { ...target, parentProjectId: parent }, operation,
      title: "project" in dialog ? dialog.project?.title ?? target.projectId : "session" in dialog ? dialog.session.title : target.projectId,
      ...("session" in dialog ? { ownerEpoch: dialog.session.owner_epoch } : {}),
    } : null;
    const branchCommand = "session" in operation && operation.session.action === "branch" ? operation.session : undefined;
    const branchNavigation = navigation.current;
    if (branchCommand === undefined) setBranchOrigin(null);
    inFlight.current = true;
    setBusy(true);
    setOperationError(null);
    let changed = false;
    try {
      if ("project" in operation) {
        const project = await runtime.mutateProject(operation.project);
        if (!mounted.current || currentOwner.current !== owner) return;
        if (operation.project.action === "delete") forgetProject(project.project_id);
        else if (operation.project.action === "create" && project.parent_project_id !== null) {
          expandProject(project.parent_project_id);
        } else if (operation.project.action === "directory.update" && dialog?.kind === "project-folders" &&
          dialog.resumePluginConversion && available.current) {
          void projectPlugins.resumeWithFolders(dialog.project, project);
        }
      } else {
        const session = await runtime.mutateSession(operation.session);
        if (!mounted.current || currentOwner.current !== owner) return;
        if (workspaceId !== null && session.session.source_workspace_id !== workspaceId) throw new Error("llm.interactive.session_scope_mismatch");
        if (operation.session.action === "delete") {
          forgetSession(session.project_id, session.session.conversation_id);
        } else if (operation.session.action === "create") {
          checkCreatedSession(session, operation.session);
          if (session.title !== operation.session.request.title) throw new Error("llm.interactive.session_scope_mismatch");
          adoptCreatedSession(session, first);
        } else if (operation.session.action === "branch") {
          rememberBranch(session, operation.session);
          if (available.current && navigation.current === branchNavigation) adoptCreatedSession(session);
        } else {
          setSelected((value) => value?.session.conversation_id === session.session.conversation_id ? session : value);
        }
      }
      setDialog(null);
      setUnconfirmed(null);
      changed = true;
    } catch (cause) {
      if (!mounted.current || currentOwner.current !== owner) return;
      const code = interactiveErrorCode(cause);
      const updateFolders = "project" in operation && operation.project.action === "directory.update";
      const foldersWriteFailed = updateFolders && code === "conversation.framework.project_directory_write_failed";
      const branchRejected = branchCommand === undefined ? null : branchFailureText(code);
      const refusal = interactiveMutationRefusalReason(cause);
      const uncertain = branchRejected === null && !foldersWriteFailed && refusal === null;
      const staleFolders = updateFolders && code === "conversation.framework.project_directory_revision_conflict";
      if (uncertain && management !== null) {
        const records = [...currentManagementLocks.current, management];
        currentManagementLocks.current = records;
        setManagementLocks(records);
      } else setUnconfirmed(uncertain ? { owner, operation, ...(first === undefined ? {} : { first }) } : null);
      setOperationError(branchCommand !== undefined ? uncertain ? "分支创建结果未确认。请核对原操作。"
        : branchRejected ?? `未能创建分支：${refusal ?? "操作未接纳"}。原会话未改动。`
        : uncertain ? management === null ? "操作结果未确认。请核对原操作，不要重复提交。" : null
          : staleFolders ? "项目已变更，请重新打开文件夹设置。"
        : foldersWriteFailed ? "未保存文件夹设置，原授权保留。可重试。" : `目录操作未接纳：${refusal ?? "操作条件不满足"}。`);
      if (uncertain || staleFolders) setDialog(null);
      if (staleFolders) deferredDirectoryRead.current = true;
    } finally {
      inFlight.current = false;
      const reload = changed || deferredDirectoryRead.current;
      deferredDirectoryRead.current = false;
      if (mounted.current) {
        setBusy(false);
        if (reload && currentOwner.current === owner) void latestRefresh.current();
      }
    }
  }

  async function reconcile() {
    if (!available.current || inFlight.current || unknown === null) return;
    if (runtime.readDirectoryReceipt === undefined) { setOperationError("原操作回执不可读取，结果仍未确认。"); return; }
    inFlight.current = true;
    setBusy(true);
    setOperationError(null);
    try {
      const { operation, first } = unknown;
      const branchNavigation = navigation.current;
      const stillCurrent = () => mounted.current && available.current && currentReferenceScope.current === referenceScope;
      const receipt = await runtime.readDirectoryReceipt(operation);
      if (!stillCurrent()) return;
      if (receipt.status === "unknown") { setOperationError("未找到已确认回执，不能判断操作是否生效。"); return; }
      if ("session" in operation && operation.session.action === "branch" && receipt.conversation_id !== null) {
        const session = await readCreatedSession(runtime, receipt.project_id, receipt.conversation_id, stillCurrent);
        if (!stillCurrent()) return;
        if (session === null) { setOperationError("分支已创建，但会话暂不可打开。请刷新后重试。"); return; }
        rememberBranch(session, operation.session);
        if (localBranch && navigation.current === branchNavigation) adoptCreatedSession(session);
      }
      if (first !== undefined && "session" in operation && operation.session.action === "create") {
        if (receipt.conversation_id === null || (operation.session.request.project_id !== null && operation.session.request.project_id !== receipt.project_id)) {
          throw new Error("llm.interactive.session_scope_mismatch");
        }
        const session = await readCreatedSession(runtime, receipt.project_id, receipt.conversation_id, stillCurrent);
        if (!stillCurrent()) return;
        if (session === null) { setOperationError("已确认会话已创建，但会话资料暂不可用，原消息仍保留。"); return; }
        checkCreatedSession(session, operation.session);
        adoptCreatedSession(session, first, true);
        setOperationError("已确认会话已创建。原消息已保留，请在该会话中发送。");
      }
      if ("project" in operation && operation.project.action === "delete") forgetProject(receipt.project_id);
      if ("session" in operation && operation.session.action === "delete" && receipt.conversation_id !== null) {
        forgetSession(receipt.project_id, receipt.conversation_id);
      }
      setUnconfirmed(null);
      deferredDirectoryRead.current = false;
      await refresh();
    } catch {
      if (mounted.current && available.current && currentReferenceScope.current === referenceScope) setOperationError("原操作回执暂未确认。");
    } finally {
      inFlight.current = false;
      if (mounted.current) {
        setBusy(false);
        if (deferredDirectoryRead.current) {
          deferredDirectoryRead.current = false;
          void latestRefresh.current();
        }
      }
    }
  }

  function expandProject(id: string, parent?: string | null) {
    setCollapsedProjects((current) => {
      const next = new Set(current);
      next.delete(id);
      if (parent) next.delete(parent);
      return next.size !== current.size ? next : current;
    });
  }

  function toggleProject(id: string) {
    setCollapsedProjects((current) => {
      const next = new Set(current);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function openCompose(project: InteractiveProject | null) {
    if (!available.current || currentOwner.current !== owner || inFlight.current || unknown !== null || dialog !== null || projectPluginBlocked ||
      managementLocked(projectTarget(project)) ||
      (project !== null && !readCurrent.current.projects.some((entry) => entry.project_id === project.project_id && entry.capabilities.create_session))) return;
    navigation.current += 1;
    setCompose((current) => ({ key: current.key + 1, project }));
    setSelected(null);
    setFolderInfo(null);
    setOperationError(null);
    plugins.close();
    projectPlugins.close();
    schedules.close();
  }

  function sendCompose(input: ComposeMessage) {
    if (!available.current || currentReferenceScope.current !== referenceScope || navigation.current !== visibleNavigation ||
      selected !== null || dialog !== null || unknown !== null || inFlight.current || directory.loading || directory.error !== null ||
      schedules.isOpen || plugins.view !== null || projectPlugins.projectId !== null || projectPluginBlocked || document.visibilityState === "hidden" ||
      managementLocked(projectTarget(compose.project)) ||
      !composeTargetAvailable(compose, readCurrent.current)) return;
    const body = input.text.trim();
    if (!body || interactiveMessageTextError(body) !== null) return;
    const title = Array.from(body.replace(/\s+/gu, " ")).slice(0, 20).join("").trimEnd();
    if (!validInteractiveTitle(title)) return;
    const isCurrent = () => mounted.current && currentReferenceScope.current === referenceScope &&
      navigation.current === visibleNavigation && document.visibilityState !== "hidden";
    void apply({ session: { action: "create", request: { mutation_id: conversationSessionMutationId(),
      project_id: compose.project?.project_id ?? null, title } } }, { ...input, text: body, target: compose, isCurrent });
  }

  function createBranch(source: Session, boundary: InteractiveSummaryBoundary) {
    if (!available.current || currentOwner.current !== owner || inFlight.current || unknown !== null || dialog !== null || source.can_branch !== true ||
      managementLocked(sessionTarget(source)) ||
      selected === null || sessionKey(selected) !== sessionKey(source) || navigation.current !== visibleNavigation ||
      schedules.isOpen || plugins.view !== null || projectPlugins.projectId !== null || projectPluginBlocked || document.visibilityState === "hidden") return;
    setBranchOrigin({ owner, key: sessionKey(source) });
    void apply({ session: { action: "branch", request: { mutation_id: conversationSessionMutationId(),
      project_id: source.logical_project ? null : source.project_id,
      source: { ...interactiveScopeOf(source), owner_epoch: source.owner_epoch, ...boundary } } } });
  }

  function selectSession(session: Session) {
    if (projectPluginBlocked) return;
    if (selected === null || sessionKey(selected) !== sessionKey(session) || schedules.isOpen || plugins.view !== null || projectPlugins.projectId !== null) navigation.current += 1;
    schedules.close(); plugins.close(); projectPlugins.close(); setCompose(homeCompose); setSelected(session); setFolderInfo(null);
  }

  async function selectLinkedSession(link: string) {
    const resolve = runtime.resolveSessionLink;
    if (!linkRoute.ready || currentLinkRoute.current !== linkRoute || navigation.current !== visibleNavigation || workspaceId === null ||
        resolve === undefined) throw new Error("conversation.framework.session_link_unavailable");
    const which = ++linkReadSequence.current;
    const current = () => mounted.current && available.current && currentLinkRoute.current === linkRoute &&
      navigation.current === visibleNavigation && which === linkReadSequence.current;
    try {
      const target = await resolve(link, workspaceId);
      if (!current()) return;
      if (target.state !== "open" || target.session.source_workspace_id !== workspaceId) {
        throw new Error("conversation.framework.session_link_unavailable");
      }
      selectSession(target);
    } catch (cause) {
      if (current()) throw cause;
    }
  }

  async function selectBranch(target: Session) {
    if (!branchRoute.ready || currentBranchRoute.current !== branchRoute || workspaceId === null || navigation.current !== visibleNavigation ||
      currentReferenceScope.current !== referenceScope || !available.current || target.session.source_workspace_id !== workspaceId) return;
    const which = ++branchReadSequence.current;
    const current = () => mounted.current && available.current && currentReferenceScope.current === referenceScope &&
      currentBranchRoute.current === branchRoute && navigation.current === visibleNavigation && which === branchReadSequence.current;
    setBranchRead({ route: branchRoute, nav: visibleNavigation, state: "reading" });
    try {
      const live = await readCreatedSession(runtime, target.project_id, target.session.conversation_id, current);
      if (!current()) return;
      if (live === null || live.state !== "open" || live.session.source_workspace_id !== workspaceId || sessionKey(live) !== sessionKey(target)) {
        throw new Error("conversation_reference_changed");
      }
      setBranchRead(null);
      selectSession(live);
    } catch {
      if (!current()) return;
      setBranchRead({ route: branchRoute, nav: visibleNavigation, state: "unavailable" });
      void refresh("preserve");
    }
  }

  function submit(title: string, permission: InteractivePermissionMode, directoryRef?: string) {
    if (dialog === null || dialog.kind === "project-folders" || unknown !== null || managementLocked(dialogTarget(dialog), dialog.kind === "project-delete")) return;
    if ((dialog.kind.endsWith("create") || dialog.kind.endsWith("rename")) && !validInteractiveTitle(title)) return;
    const mutation = { mutation_id: conversationSessionMutationId() };
    const cleanTitle = title.trim();
    switch (dialog.kind) {
      case "project-create": void apply({ project: { action: "create", request: { ...mutation, title: cleanTitle,
        ...(dialog.parent === undefined ? {} : { parent_project_id: dialog.parent.project_id }),
        ...(directoryRef === undefined ? {} : { directory_selection_ref: directoryRef }) } } }); break;
      case "project-rename": void apply({ project: { action: "rename", request: { ...mutation, project_id: dialog.project.project_id,
        expected_revision: dialog.project.revision, title: cleanTitle } } }); break;
      case "project-delete": void apply({ project: { action: "delete", request: { ...mutation, project_id: dialog.project.project_id,
        expected_revision: dialog.project.revision, confirm_internal_only: true } } }); break;
      case "session-create": void apply({ session: { action: "create", request: { ...mutation, project_id: dialog.project?.project_id ?? null,
        title: cleanTitle, permission_mode: permission } } }); break;
      case "session-rename": void apply({ session: { action: "rename", request: { ...mutation, ...interactiveScopeOf(dialog.session),
        expected_revision: dialog.session.revision, title: cleanTitle } } }); break;
      case "session-policy": void apply({ session: { action: "policy.update", request: { ...mutation, ...interactiveScopeOf(dialog.session),
        expected_revision: dialog.session.revision, expected_owner_epoch: dialog.session.owner_epoch, permission_mode: permission } } }); break;
      case "session-delete": void apply({ session: { action: "delete", request: { ...mutation, ...interactiveScopeOf(dialog.session),
        expected_revision: dialog.session.revision, expected_owner_epoch: dialog.session.owner_epoch } } }); break;
    }
  }

  const edit = (next: Dialog) => {
    if (!available.current || currentOwner.current !== owner || inFlight.current || unknown !== null || projectPluginBlocked ||
      managementLocked(dialogTarget(next), next.kind === "project-delete")) return;
    navigation.current += 1;
    if (next.kind === "session-create") { schedules.close(); plugins.close(); projectPlugins.close(); }
    if (next.kind === "project-folders") setFolderInfo({ owner, projectId: next.project.project_id });
    setOperationError(null);
    setDialog({ owner, value: next });
  };
  const close = () => { if (!busy) setDialog(null); };
  const canManageProjects = active && currentOwner.current === owner && !inFlight.current && unknown === null && dialog === null && !projectPluginBlocked &&
    !plugins.busy && !plugins.unknown && !plugins.servicePending;
  function openProjectPlugin(project: InteractiveProject, landing: ProjectPluginLanding = "home") {
    if (!canManageProjects) return;
    navigation.current += 1;
    schedules.close(); plugins.close();
    projectPlugins.open(project, landing);
  }
  function locateProjectPluginFolders(project: InteractiveProject) {
    if (active || owner.workspaceId === null || owner.presentationOwnerId === null || runtime.projectPlugins === undefined ||
      project.parent_project_id !== null || project.project_plugin === undefined || project.project_plugin_pending ||
      !project.capabilities.inspect_project_plugin || !project.capabilities.manage_project_plugin || !project.capabilities.set_directories ||
      projectPluginOperations.read().pending !== null || projectPluginOperations.read().running) return false;
    requestedPluginFolders.current = { owner, id: project.project_id, pluginId: project.project_plugin.plugin_id };
    return true;
  }
  const openPluginLocation = useRef(openProjectPlugin);
  openPluginLocation.current = openProjectPlugin;
  useEffect(() => {
    if (!active) return;
    return () => { if (requestedPluginFolders.current?.owner === owner) requestedPluginFolders.current = null; };
  }, [active, owner]);
  useEffect(() => {
    const request = requestedPluginFolders.current;
    if (!canManageProjects || directory.loading || request === null || request.owner !== owner) return;
    let live = true;
    const initialNavigation = navigation.current;
    const current = () => live && available.current && currentOwner.current === owner && requestedPluginFolders.current === request;
    void readManagementTarget(runtime, { projectId: request.id }, workspaceId, current).then(project => {
      if (!current()) return;
      requestedPluginFolders.current = null;
      if (navigation.current !== initialNavigation) return;
      if (project == null || "session" in project || project.parent_project_id !== null || project.project_plugin?.plugin_id !== request.pluginId ||
        project.project_plugin_pending || !project.capabilities.inspect_project_plugin || !project.capabilities.manage_project_plugin ||
        !project.capabilities.set_directories) {
        setOperationError("当前无法打开这个项目的文件夹设置。");
        return;
      }
      projectParents.set(project.project_id, project.parent_project_id);
      setDirectory(value => ({ ...value, projects: merged(value.projects, [project], entry => entry.project_id, true) }));
      openPluginLocation.current(project, "files");
    }, () => {
      if (!current()) return;
      requestedPluginFolders.current = null;
      if (navigation.current === initialNavigation) setOperationError("暂时无法读取项目文件夹设置。");
    });
    return () => { live = false; };
  }, [canManageProjects, directory.loading, owner, projectParents, runtime, workspaceId]);
  function onCreatedProjectPlugin(projectId: string) {
    if (!mounted.current || currentReferenceScope.current !== referenceScope) return;
    setCreateProjectPluginFor(null);
    navigation.current += 1;
    schedules.close(); plugins.close();
    projectPlugins.openCreated(projectId);
    void latestRefresh.current();
  }
  const projectManagement: LocalProjectPluginManagement | undefined = runtime.projectPlugins === undefined ? undefined : {
    busy: projectPluginBlocked,
    entries: directory.projects.flatMap((project) => project.parent_project_id === null && project.capabilities.inspect_project_plugin &&
      (project.project_plugin !== undefined || project.project_plugin_pending) ? [{
        id: project.project_id, title: project.project_plugin?.name ?? project.title, open: () => openProjectPlugin(project),
      }] : []),
    ...(runtime.projectPlugins.create === undefined ? {} : { create: () => { if (canManageProjects) setCreateProjectPluginFor(referenceScope); } }),
    ...(projectArchives.available ? { importArchive: () => { if (canManageProjects) void projectArchives.previewImport(); } } : {}),
  };
  const managementNotices: ManagementNotice[] = managementLocks.filter((lock) => sameDirectoryOwner(lock.owner, owner)).map((lock) => {
    const status = lock.check?.scope === referenceScope ? lock.check.status : undefined;
    const subject = lock.target.conversationId === undefined ? "项目" : "会话";
    const detail = status === "unchanged" ? "当前版本未变，可解除锁定。"
      : status === "changed" ? "目标状态已变化，仍不能确认原操作。"
        : status === "unavailable" ? "暂时无法核对目标。" : "请核对原操作，不要重复提交。";
    const mutationId = ("project" in lock.operation ? lock.operation.project : lock.operation.session).request.mutation_id;
    return { key: mutationId, text: `${subject}「${lock.title}」的管理操作结果未确认。${detail}`, checking: status === "checking",
      canRelease: status === "unchanged" && !directory.loading && directory.error === null,
      check: () => void checkManagementLock(lock), release: () => releaseManagementLock(lock) };
  });
  return <WorkspaceContext.Provider value={{ active, composeVisible, workspaceId, presentationOwnerId, directory, selected, compose, openCompose, sendCompose,
    folderInfoProjectId: folderInfo?.owner === owner ? folderInfo.projectId : null,
    select: selectSession, edit, runtime, sessionState, refresh: refreshFromSidebar, managementLocked, resolveManagementAncestry, managementNotices,
    collapsedProjects, toggleProject, renderBrowser, openLink, selectLinkedSession, documents,
    attachmentRuntime: attachmentRuntime ?? null, voiceRuntime: voiceRuntime ?? null,
    nativeFilesAvailable, surfaceBlocked: dialog !== null || projectPlugins.dialog !== null || creatingProjectPlugin ||
      projectArchives.dialog !== null || projectArchives.busy, siblingCreated,
    branch: createBranch, branchLinks, selectBranch: (target) => { void selectBranch(target); },
    branchRead: branchRead?.route === branchRoute && branchRead.nav === visibleNavigation ? branchRead.state : null,
    branchPending: localBranch && busy,
    branchDisabledReason: unknown !== null ? "请先核对上一次操作。"
      : selected !== null && managementLocked(sessionTarget(selected)) ? "请先核对此会话的管理操作。"
      : (busy && !localBranch) || dialog !== null ? "请先完成当前目录操作。" : undefined,
    branchNotice: localBranch && operationError !== null ? { error: operationError, unknown: unknown !== null, busy,
      retry: () => { if (unknown !== null && "session" in unknown.operation && unknown.operation.session.action === "branch") void apply(unknown.operation); } } : null,
    plugins: { ...plugins, open: (view) => { if (!projectPluginBlocked) { navigation.current += 1; projectPlugins.close(); plugins.open(view); } } },
    projectPlugins, projectManagement, projectArchives,
    exportProjectPlugin: (project) => {
      if (canManageProjects && !managementLocked(projectTarget(project)) && !projectPlugins.skillChanges.forProject(project.project_id)?.operation &&
        project.parent_project_id === null && project.capabilities.manage_project_plugin &&
        project.project_plugin !== undefined && !project.project_plugin_pending) void projectArchives.previewExport(project);
    },
    editProjectPlugin: (project, action) => {
      if (!canManageProjects || managementLocked(projectTarget(project), action === "delete")) return;
      navigation.current += 1;
      schedules.close(); plugins.close();
      void projectPlugins.edit(project, action);
    },
    openProjectPlugin, locateProjectPluginFolders,
    scheduleDirectory: scheduleReferences?.scope === referenceScope ? scheduleReferences.directory : emptyDirectory,
    schedules: { ...schedules, show: () => { if (projectPluginBlocked) return false;
      const opened = schedules.show(); if (opened) { navigation.current += 1; plugins.close(); projectPlugins.close(); } return opened; } },
    locked: busy || unknown !== null || projectPluginBlocked, creating: busy && unknown === null && dialog === null,
    unknown: unknown !== null && !busy, reconcile: () => void reconcile(), operationError: localBranch ? null : operationError }}>
    <InteractiveSchedulesStyles />
    <ProjectPluginOperationScope.Provider value={projectPluginOperations}>
      <SidebarContext.Provider value={sidebar}>{children}</SidebarContext.Provider>
    </ProjectPluginOperationScope.Provider>
    {creatingProjectPlugin ? <ProjectPluginCreate runtime={runtime} onClose={() => setCreateProjectPluginFor(null)} onCreated={onCreatedProjectPlugin} /> : null}
    <ProjectPluginArchiveDialog controller={projectArchives} onImported={(value) => onCreatedProjectPlugin(value.project_id)} />
    {projectPlugins.dialog !== null ? <ProjectPluginDialog key={`${projectPlugins.dialog.project.project_id}/${projectPlugins.dialog.action}`}
      dialog={projectPlugins.dialog} busy={projectPlugins.busy} error={projectPlugins.error}
      onSetFolders={(project) => {
        if (!active || currentOwner.current !== owner || inFlight.current || projectPlugins.busy || unknown !== null || dialog !== null ||
          managementLocked(projectTarget(project)) || !project.capabilities.set_directories) return;
        projectPlugins.cancel();
        setOperationError(null);
        setDialog({ owner, value: { kind: "project-folders", project, resumePluginConversion: true } });
      }}
      onCancel={projectPlugins.cancel} onSubmit={(value) => void projectPlugins.submit(value)} /> : null}
    {!active || dialog === null ? null : dialog.kind === "project-folders" ? <ProjectFoldersDialog key={dialog.project.project_id} project={dialog.project}
      busy={busy} error={operationError} onCancel={close} selectDirectory={runtime.selectProjectDirectory}
      onSubmit={(request) => { if (unknown === null && currentOwner.current === owner) void apply({ project: { action: "directory.update", request } }); }} />
      : <DirectoryDialog dialog={dialog} busy={busy} unknown={unknown !== null} error={operationError}
        onCancel={close} onSubmit={submit} selectDirectory={runtime.selectProjectDirectory} policyDefaults={runtime.policyDefaults} />}
  </WorkspaceContext.Provider>;
}

function branchFailureText(code: string): string | null {
  if (code === "conversation.framework.branch_boundary_invalid") return "这条消息不是已确认的最终总结。";
  if (code === "conversation.framework.branch_history_too_large") return "已有记录过长，无法从这条总结创建分支。";
  if (code === "conversation.framework.branch_history_unavailable") return "暂时无法读取分支所需的历史记录。";
  if (code === "conversation.framework.branch_denied" || code === "conversation.framework.session_denied") return "当前会话不可用于创建分支。";
  return null;
}

function composeTargetAvailable(compose: ComposeTarget, directory: Directory) {
  const projectId = compose.project?.project_id;
  if (projectId === undefined) return true;
  const project = directory.projects.find((entry) => entry.project_id === projectId);
  return project?.capabilities.create_session ?? directory.projectsNext !== null;
}

async function readCreatedSession(runtime: InteractiveConversationRuntime, projectId: string, conversationId: string, isCurrent: () => boolean) {
  const visited = new Set<string>();
  let cursor: string | null = null;
  for (let pageIndex = 0; pageIndex < 32; pageIndex += 1) {
    const page = await runtime.listSessions(cursor, projectId);
    if (!isCurrent() || page.sessions.some((entry) => entry.project_id !== projectId)) return null;
    const session = page.sessions.find((entry) => entry.session.conversation_id === conversationId);
    if (session !== undefined) return session;
    if (page.nextCursor === null || visited.has(page.nextCursor)) break;
    cursor = page.nextCursor;
    visited.add(cursor);
  }
  return null;
}

async function readManagementTarget(runtime: InteractiveConversationRuntime, target: DirectoryTarget, workspaceId: string | null, current: () => boolean) {
  const visited = new Set<string>();
  let cursor: string | null = null;
  for (let pageIndex = 0; pageIndex < 32 && current(); pageIndex += 1) {
    if (target.conversationId === undefined) {
      const page: Awaited<ReturnType<InteractiveConversationRuntime["listProjects"]>> = await runtime.listProjects(cursor);
      if (!current()) return undefined;
      const row = page.projects.find((project) => project.project_id === target.projectId);
      if (row !== undefined) return row;
      cursor = page.nextCursor;
    } else {
      const page: Awaited<ReturnType<InteractiveConversationRuntime["listSessions"]>> = await runtime.listSessions(cursor, target.projectId);
      if (!current() || page.sessions.some((session) => session.project_id !== target.projectId ||
        workspaceId !== null && session.session.source_workspace_id !== workspaceId)) return undefined;
      const row = page.sessions.find((session) => session.session.conversation_id === target.conversationId);
      if (row !== undefined) return row.state === "open" ? row : null;
      cursor = page.nextCursor;
    }
    if (cursor === null) return null;
    if (visited.has(cursor)) return undefined;
    visited.add(cursor);
  }
  // A partial or failed read cannot establish that the target is gone.
  return undefined;
}

function merged<T>(before: readonly T[], after: readonly T[], key: (value: T) => string, append: boolean): readonly T[] {
  const values = new Map((append ? before : []).map((entry) => [key(entry), entry]));
  for (const entry of after) values.set(key(entry), entry);
  return [...values.values()];
}

async function directoryPrefix<T>(read: (cursor: string | null) => Promise<Readonly<{ rows: readonly T[]; nextCursor: string | null }>>,
  count: number, start: string | null, current: () => boolean) {
  const rows: T[] = [];
  const visited = new Set<string>();
  let cursor = start;
  let pages = 0;
  do {
    if (!current()) return null;
    if (cursor !== null && visited.has(cursor)) throw new Error("llm.interactive.directory_cursor_cycle");
    if (cursor !== null) visited.add(cursor);
    const page = await read(cursor);
    rows.push(...page.rows);
    cursor = page.nextCursor;
    pages += 1;
  } while (pages < count && cursor !== null);
  return { rows, nextCursor: cursor, pages };
}

function supplementDirectory<T>(directory: readonly T[], supplemental: readonly T[], key: (value: T) => string): readonly T[] {
  if (supplemental.length === 0) return directory;
  const existing = new Set(directory.map(key));
  const missing = supplemental.filter((entry) => !existing.has(key(entry)));
  return missing.length === 0 ? directory : [...directory, ...missing];
}

function ProjectFoldersDialog({ project, busy, error, onCancel, onSubmit, selectDirectory }: Readonly<{
  project: InteractiveProject; busy: boolean; error: string | null; onCancel: () => void;
  onSubmit: (request: ProjectFolderUpdate) => void;
  selectDirectory: InteractiveConversationRuntime["selectProjectDirectory"];
}>) {
  const [retained, setRetained] = useState(project.directories ?? []);
  const [selected, setSelected] = useState<readonly DirectorySelection[]>([]);
  const [selecting, setSelecting] = useState(false);
  const [selectionError, setSelectionError] = useState<string | null>(null);
  const pickerInFlight = useRef(false);
  const live = useRef(false);
  const mutation = useRef<string | null>(null);
  useEffect(() => { live.current = true; return () => { live.current = false; }; }, []);
  const rows = [
    ...retained.map((item) => ({ id: item.grant_ref, path: item.display_path,
      remove: () => setRetained((items) => items.filter((entry) => entry.grant_ref !== item.grant_ref)) })),
    ...selected.map((item) => ({ id: item.directory_selection_ref, path: item.display_path,
      remove: () => setSelected((items) => items.filter((entry) => entry.directory_selection_ref !== item.directory_selection_ref)) })),
  ];
  const full = rows.length >= interactiveProjectDirectoryLimit;
  const changed = retained.length !== (project.directories?.length ?? 0) || selected.length > 0;

  async function chooseFolder() {
    if (busy || full || pickerInFlight.current) return;
    pickerInFlight.current = true;
    setSelecting(true);
    setSelectionError(null);
    try {
      const picked = await selectDirectory({ request_id: conversationSessionMutationId(), project_id: project.project_id });
      if (!live.current || picked.status === "cancelled") return;
      if (rows.some((item) => item.path === picked.display_path)) { setSelectionError("该文件夹已在列表中。"); return; }
      mutation.current = null;
      setSelected((items) => [...items, picked]);
    } catch (cause) {
      if (live.current) setSelectionError(`未能选择文件夹（${interactiveErrorCode(cause)}）。`);
    } finally {
      pickerInFlight.current = false;
      if (live.current) setSelecting(false);
    }
  }

  return <LocalConfirmationForm title="设置项目文件夹" icon={FolderOpen} busy={busy || selecting} disabled={!changed}
    error={selectionError ?? error} onCancel={onCancel} onConfirm={() => {
      if (pickerInFlight.current || !changed) return;
      mutation.current ??= conversationSessionMutationId();
      onSubmit({ mutation_id: mutation.current, project_id: project.project_id, expected_revision: project.revision,
        retain_grant_refs: retained.map((item) => item.grant_ref), directory_selection_refs: selected.map((item) => item.directory_selection_ref) });
    }}>
    <p className="interactive-folder-path">{project.title} · {rows.length} 个文件夹</p>
    {rows.length > 0 ? <ul className="interactive-project-folder-list" aria-label="项目文件夹">
      {rows.map((row, index) => <li key={row.id}>
        <code className="interactive-folder-path">{row.path ?? "路径不可用"}</code>
        <button type="button" className="interactive-session__control" title="移除文件夹授权" aria-label={`移除文件夹 ${index + 1}`}
          disabled={busy || selecting} onClick={() => { row.remove(); mutation.current = null; setSelectionError(null); }}>
          <X size={16} aria-hidden="true" />
        </button>
      </li>)}
    </ul> : null}
    <div className="interactive-folder-actions">
      <button type="button" className="interactive-session__control" disabled={busy || selecting || full} onClick={() => void chooseFolder()}>
        <FolderPlus size={16} aria-hidden="true" />{selecting ? "正在选择" : "添加文件夹"}
      </button>
    </div>
  </LocalConfirmationForm>;
}

function DirectoryDialog({ dialog, busy, unknown, error, onCancel, onSubmit, selectDirectory, policyDefaults }: Readonly<{
  dialog: Exclude<Dialog, { kind: "project-folders" }>; busy: boolean; unknown: boolean; error: string | null; onCancel: () => void;
  onSubmit: (title: string, permission: InteractivePermissionMode, directoryRef?: string) => void;
  selectDirectory: InteractiveConversationRuntime["selectProjectDirectory"];
  policyDefaults?: InteractiveConversationRuntime["policyDefaults"];
}>) {
  const deleting = dialog.kind === "project-delete" || dialog.kind === "session-delete";
  const policy = dialog.kind === "session-policy";
  const title = dialog.kind.startsWith("project") ? "项目" : "会话";
  const [name, setName] = useState(dialog.kind === "project-rename" ? dialog.project.title : dialog.kind === "session-rename" ? dialog.session.title : "");
  const [permission, setPermission] = useState<InteractivePermissionMode>(policy ? dialog.session.permission_mode : "user_approval");
  const modeRelevant = dialog.kind === "session-create" || policy;
  const [allowedModes, setAllowedModes] = useState<readonly InteractivePermissionMode[] | null>(
    modeRelevant && policyDefaults ? null : interactivePermissionModes,
  );
  const [modeError, setModeError] = useState(false);
  useEffect(() => {
    if (!modeRelevant || !policyDefaults) return;
    let live = true;
    void policyDefaults().then((value) => {
      if (!live) return;
      setAllowedModes(value.allowed_modes);
      if (!policy || !value.allowed_modes.includes(dialog.session.permission_mode)) setPermission(value.default_mode);
    }, () => { if (live) setModeError(true); });
    return () => { live = false; };
  }, [dialog, modeRelevant, policy, policyDefaults]);
  const [selection, setSelection] = useState<DirectorySelection | null>(null);
  const [selecting, setSelecting] = useState(false);
  const [selectionError, setSelectionError] = useState<string | null>(null);
  const pickerInFlight = useRef(false);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  async function chooseFolder() {
    if (busy || unknown || pickerInFlight.current) return;
    pickerInFlight.current = true;
    setSelecting(true);
    setSelectionError(null);
    try {
      const result = await selectDirectory({ request_id: conversationSessionMutationId() });
      if (alive.current && result.status === "selected") setSelection(result);
    } catch (cause) {
      if (alive.current) setSelectionError(`未能选择文件夹（${interactiveErrorCode(cause)}）。`);
    } finally {
      pickerInFlight.current = false;
      if (alive.current) setSelecting(false);
    }
  }
  if (deleting) {
    return <LocalConfirmationLayer model={{ title: `删除${title}？`,
      summary: dialog.kind === "project-delete" ? "将移除此项目及其子项目和会话的内部记录，不删除本机文件夹及文件。"
        : "只删除软件内部的会话记录和附件，不删除本机文件夹及文件。",
      details: [], risk: "consequential", cancelLabel: "取消", confirmLabel: "删除" }}
      busy={busy || unknown} error={error} onCancel={onCancel} onConfirm={() => onSubmit("", permission)} />;
  }
  const valid = (!modeRelevant || allowedModes?.includes(permission) === true) &&
    (policy ? permission !== dialog.session.permission_mode : validInteractiveTitle(name));
  const heading = policy ? "修改会话审批模式" : dialog.kind === "project-create" && dialog.parent
    ? "新建子项目" : `${dialog.kind.endsWith("rename") ? "重命名" : "新建"}${title}`;
  const icon = policy ? ShieldCheck : dialog.kind === "project-create" ? FolderPlus : dialog.kind.endsWith("rename") ? Pencil : SquarePen;
  return <LocalConfirmationForm title={heading} icon={icon} busy={busy || selecting} disabled={unknown || !valid}
    error={error ?? selectionError ?? (modeError ? "未能读取当前审批权限。" : null)}
    onCancel={onCancel} onConfirm={() => { if (!pickerInFlight.current) onSubmit(name, permission, selection?.directory_selection_ref); }}>
      {!policy ? <label className="interactive-dialog-field"><span>{title}名称</span><input autoFocus value={name} maxLength={INTERACTIVE_TITLE_LIMIT} disabled={busy || unknown || selecting} onChange={(event) => setName(event.currentTarget.value)} /></label> : null}
      {dialog.kind === "project-create" && dialog.parent ? <p className="interactive-folder-path">上级项目：{dialog.parent.title}</p> : null}
      {dialog.kind === "project-create" ? <div className="interactive-dialog-field">
        <span>项目文件夹</span>
        <div className="interactive-folder-actions">
          <button type="button" className="interactive-session__control" disabled={busy || unknown || selecting} onClick={() => void chooseFolder()}>
            <FolderOpen size={16} aria-hidden="true" />{selecting ? "正在选择" : "选择本机文件夹"}
          </button>
          {selection ? <button type="button" className="interactive-session__control" title="清除所选文件夹" aria-label="清除所选文件夹"
            disabled={busy || unknown || selecting} onClick={() => { setSelection(null); setSelectionError(null); }}><X size={16} aria-hidden="true" /></button> : null}
        </div>
        <span className="interactive-folder-path" role="status" title={selection?.display_path}>{selection?.display_path ?? "使用内部项目目录"}</span>
      </div> : null}
      {modeRelevant ? <label className="interactive-dialog-field"><span>审批模式</span><select value={permission} disabled={busy || unknown || allowedModes === null}
        onChange={(event) => { const next = interactivePermissionModes.find((mode) => mode === event.currentTarget.value); if (next) setPermission(next); }}>
        {(allowedModes ?? [permission]).map((mode) => <option value={mode} key={mode}>{permissionModeLabels[mode]}</option>)}
      </select></label> : null}
      {policy ? <p className="interactive-folder-path">新设置在下一次发送后生效，不影响已接纳的操作。</p> : null}
      {modeRelevant && permission === "full" ? <p className="interactive-folder-path">{fullApprovalHostCommandNotice}</p> : null}
  </LocalConfirmationForm>;
}

type MenuTarget = Readonly<{ kind: "project" | "session"; id: string; x: number; y: number; anchor: HTMLButtonElement }>;
const sessionStatusBadge = {
  running: { label: "运行中", Icon: LoaderCircle },
  queued: { label: "排队中", Icon: Clock3 },
  waiting_approval: { label: "等待审批", Icon: ShieldCheck },
  unconfirmed: { label: "状态待确认", Icon: CircleHelp },
} as const;
export type InteractiveConversationPlugin = Readonly<{ id: string; title: string; open: () => void; selected?: boolean }>;

function ActivityBadge({ statuses, id }: Readonly<{ statuses: Iterable<keyof typeof sessionStatusBadge>; id?: string }>) {
  const counts = { waiting_approval: 0, running: 0, queued: 0, unconfirmed: 0 };
  for (const status of statuses) counts[status]++;
  const types = (Object.keys(counts) as (keyof typeof counts)[]).filter((key) => counts[key] > 0);
  const first = types[0];
  if (first === undefined) return null;
  const label = types.map((key) => `${sessionStatusBadge[key].label}：${counts[key]} 个会话`).join("，");
  const Icon = sessionStatusBadge[first].Icon;
  return <span id={id} role="img" aria-label={label} title={label} className="interactive-activity-summary" data-activity-summary={first}>
    <Icon size={14} aria-hidden="true" className={first === "running" ? "spin" : undefined} />
  </span>;
}

export function InteractiveWorkbenchActivity() {
  const sidebar = useContext(SidebarContext);
  return <ActivityBadge statuses={sidebar.activity.values()} />;
}

export function InteractiveWorkbenchSidebar({ plugins }: Readonly<{ plugins?: readonly InteractiveConversationPlugin[] }> = {}) {
  const workspace = useContext(WorkspaceContext);
  const ready = workspace?.active === true;
  const directory = workspace?.directory ?? emptyDirectory;
  const sidebar = useContext(SidebarContext);
  const lastCatalog = useRef<Readonly<{ owner: string | null; workspace: string | null; generation: number }> | null>(null);
  useEffect(() => {
    if (!ready || directory.loading || directory.error !== null || workspace.locked || sidebar.catalogGeneration === null) return;
    const previous = lastCatalog.current;
    lastCatalog.current = { owner: workspace.presentationOwnerId, workspace: workspace.workspaceId, generation: sidebar.catalogGeneration };
    if (previous?.owner === workspace.presentationOwnerId && previous.workspace === workspace.workspaceId &&
      previous.generation !== sidebar.catalogGeneration) void workspace.refresh("preserve");
  }, [directory.loading, directory.error, ready, sidebar.catalogGeneration, workspace]);
  const canEdit = ready && !workspace.locked && !directory.loading && directory.error === null;
  const [target, setTarget] = useState<MenuTarget | null>(null);
  const [copyError, setCopyError] = useState<string | null>(null);
  const copyScope = useRef(0);
  useEffect(() => { setCopyError(null); setTarget(null); return () => { copyScope.current++; }; }, [workspace?.workspaceId, workspace?.presentationOwnerId, ready]);
  const [pluginsOpen, setPluginsOpen] = useState(false);
  const [expandedPluginTrees, setExpandedPluginTrees] = useState<ReadonlySet<string>>(() => new Set());
  const pluginsId = useId();
  const pluginController = workspace?.plugins;
  const openProjectPluginId = workspace?.projectPlugins.projectId ?? null;
  useEffect(() => { if (openProjectPluginId !== null) setPluginsOpen(true); }, [openProjectPluginId]);
  const installedPlugins = plugins ?? pluginController?.catalog?.plugins.flatMap((plugin) => {
    if (!plugin.enabled || plugin.effective_state !== undefined && plugin.effective_state !== "available") return [];
    const entry = (pageId: string | undefined, title: string): InteractiveConversationPlugin => ({
      id: JSON.stringify([plugin.plugin_id, pageId ?? null]), title,
      selected: pluginController.view?.kind === "page" && pluginController.view.pluginId === plugin.plugin_id &&
        pluginController.view.pageId === pageId,
      open: () => pluginController.open({ kind: "page", pluginId: plugin.plugin_id, ...(pageId === undefined ? {} : { pageId }) }),
    });
    if (plugin.pages === undefined) return plugin.has_page ? [entry(undefined, plugin.display_name)] : [];
    return plugin.pages.filter((page) => page.slot === "workbench_plugin" &&
      pageUnavailableReason(plugin, page, pluginController.runtime) === null).map((page) => entry(page.page_id, `${plugin.display_name} · ${page.name}`));
  });
  const closeMenu = useCallback(() => setTarget(null), []);
  useEffect(() => { if (!canEdit) closeMenu(); }, [canEdit, closeMenu]);
  const ordinaryProjects = useMemo(() => new Map(directory.projects.map((entry) => [entry.project_id, entry])), [directory.projects]);
  const projects = useMemo(() => supplementDirectory(directory.projects, sidebar.activeProjects, (entry) => entry.project_id),
    [directory.projects, sidebar.activeProjects]);
  const sessions = useMemo(() => supplementDirectory(directory.sessions, sidebar.activeSessions, (entry) => entry.session.conversation_id),
    [directory.sessions, sidebar.activeSessions]);
  const tree = useMemo(() => interactiveProjectTree(projects, sessions), [projects, sessions]);

  function openMenu(event: MouseEvent<HTMLButtonElement> | KeyboardEvent<HTMLButtonElement>, kind: MenuTarget["kind"], id: string, subject?: Session) {
    if ("key" in event && event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    event.preventDefault();
    if (!canEdit) return;
    if (subject !== undefined) workspace.resolveManagementAncestry(sessionTarget(subject));
    const anchor = event.currentTarget;
    const bounds = anchor.getBoundingClientRect();
    setTarget({ kind, id, anchor, x: "clientX" in event && event.clientX !== 0 ? event.clientX : bounds.left + 6,
      y: "clientY" in event && event.clientY !== 0 ? event.clientY : bounds.bottom });
  }
  function command(commandId: string, label: string, dialog: Dialog, danger = false): ContextMenuCommand {
    return { commandId, label, tone: danger ? "danger" : "default",
      disabled: workspace?.managementLocked(dialogTarget(dialog), dialog.kind === "project-delete") === true, run: () => workspace?.edit(dialog) };
  }
  const menuProject = target?.kind === "project" ? ordinaryProjects.get(target.id) : undefined;
  const canManageProjectPlugin = (project: InteractiveProject) => workspace?.projectPlugins.runtime !== undefined &&
    project.parent_project_id === null && project.capabilities.manage_project_plugin === true;
  const canInspectProjectPlugin = (project: InteractiveProject) => workspace?.projectPlugins.runtime !== undefined &&
    project.parent_project_id === null && project.capabilities.inspect_project_plugin === true;
  const isProjectPlugin = (project: InteractiveProject) => canInspectProjectPlugin(project) &&
    (project.project_plugin !== undefined || project.project_plugin_pending === true);
  const projectPluginRoots = tree.roots.filter(isProjectPlugin);
  const ordinaryRoots = tree.roots.filter((project) => !isProjectPlugin(project));
  const menuSession = target?.kind === "session" ?
    (sidebar.pinnedSessions.find((entry) => sessionKey(entry) === target.id) ??
      sessions.find((entry) => sessionKey(entry) === target.id && entry.state === "open")) : undefined;
  const commands: ContextMenuCommand[] = [];
  if (menuProject !== undefined) {
    const manageProjectPlugin = canManageProjectPlugin(menuProject);
    const managed = canInspectProjectPlugin(menuProject) && menuProject.project_plugin !== undefined;
    const pending = canInspectProjectPlugin(menuProject) && menuProject.project_plugin_pending === true;
    const pluginCommand = (action: ProjectPluginAction, label: string, danger = false): ContextMenuCommand => ({
      commandId: `project-plugin-${action}`, label, tone: danger ? "danger" : "default",
      disabled: workspace?.managementLocked(projectTarget(menuProject), action === "delete") === true,
      run: () => workspace?.editProjectPlugin(menuProject, action),
    });
    if (menuProject.capabilities.create_session) commands.push(command("new-session", "新建会话", { kind: "session-create", project: menuProject }));
    if (menuProject.parent_project_id === null && menuProject.capabilities.create_project) commands.push(command("new-project", "新建子项目", { kind: "project-create", parent: menuProject }));
    if (!pending && menuProject.capabilities.rename) commands.push(command("rename", managed ? "重命名原项目" : "重命名项目", { kind: "project-rename", project: menuProject }));
    if (!pending && menuProject.capabilities.set_directories) commands.push(command("project-folders", "设置项目文件夹", { kind: "project-folders", project: menuProject }));
    if (!pending && !managed && menuProject.capabilities.delete) commands.push(command("delete", "删除项目", { kind: "project-delete", project: menuProject }, true));
    if (pending) commands.push({ commandId: "project-plugin-pending", label: "查看未完成的项目插件操作",
      run: () => workspace?.openProjectPlugin(menuProject, "settings") });
    else if (managed) {
      commands.push({ commandId: "project-plugin-settings", label: projectPluginCommand.settings,
        run: () => workspace?.openProjectPlugin(menuProject, "settings") });
      if (manageProjectPlugin) {
        commands.push(pluginCommand("update", projectPluginCommand.update));
        if (workspace?.projectArchives.available) commands.push({ commandId: "project-plugin-export", label: projectPluginCommand.export,
        disabled: workspace.managementLocked(projectTarget(menuProject)) || Boolean(workspace.projectPlugins.skillChanges.forProject(menuProject.project_id)?.operation),
        run: () => workspace.exportProjectPlugin(menuProject) });
        commands.push(pluginCommand("release", projectPluginCommand.release), pluginCommand("delete", projectPluginCommand.delete, true));
      }
    }
    else if (!managed && manageProjectPlugin) commands.push(pluginCommand("convert", "转换为项目插件"));
  } else if (menuSession !== undefined) {
    if (sidebar.available) {
      const pinned = sidebar.keys.has(sessionKey(menuSession));
      commands.push({ commandId: pinned ? "unpin-session" : "pin-session", label: pinned ? "取消置顶" : "置顶会话",
        disabled: !pinned && sidebar.full, run: () => sidebar.setPinned(menuSession, !pinned) });
    }
    const copy = workspace?.runtime.copySessionLink;
    if (copy !== undefined) {
      const copyReference = (shortOnly: boolean) => {
        const generation = ++copyScope.current;
        setCopyError(null);
        void (async () => {
          const { link, shortId } = await copy(menuSession);
          if (copyScope.current === generation) await navigator.clipboard.writeText(shortOnly ? shortId : link);
        })().catch(() => { if (copyScope.current === generation) setCopyError("未能复制对话引用，请重新打开菜单再试。"); });
      };
      commands.push({ commandId: "copy-conversation-link", label: "复制对话 ID（链接）", run: () => copyReference(false) },
        { commandId: "copy-conversation-short-id", label: "复制短 ID", run: () => copyReference(true) });
    }
    if (menuSession.capabilities.rename) commands.push(command("rename", "重命名会话", { kind: "session-rename", session: menuSession }));
    if (menuSession.capabilities.close) commands.push(command("delete", "删除会话", { kind: "session-delete", session: menuSession }, true));
  }

  function sessionRow(session: Session, pinned = false) {
    const id = sessionKey(session);
    const status = sidebar.activity.get(id);
    const badge = status === undefined ? undefined : sessionStatusBadge[status];
    const Icon = pinned ? Pin : MessageCircle;
    return <li key={id} className="interactive-directory-row">
      <button type="button" className="interactive-directory-title" aria-current={workspace !== null && !workspace.schedules.isOpen && workspace.plugins.view === null && workspace.projectPlugins.projectId === null && workspace.selected !== null && sessionKey(workspace.selected) === id ? "page" : undefined}
        aria-label={session.title} aria-description={badge?.label} aria-keyshortcuts="Shift+F10" title={session.title} onClick={() => workspace?.select(session)}
        onContextMenu={(event) => openMenu(event, "session", id, session)} onKeyDown={(event) => openMenu(event, "session", id, session)}>
        <Icon size={14} aria-hidden="true" /><span>{session.title}</span>
        {badge === undefined ? null : <span className="interactive-directory-activity" data-session-activity={status} title={badge.label} aria-hidden="true">
          <badge.Icon size={13} className={status === "running" ? "spin" : undefined} />
        </span>}
      </button>
    </li>;
  }
  function projectRow(project: InteractiveProject, nested = false) {
    const id = project.project_id;
    const pluginRoute = isProjectPlugin(project);
    const marker = pluginRoute ? project.project_plugin : undefined;
    const pluginTreeKey = marker?.plugin_id ?? id;
    const expanded = pluginRoute ? expandedPluginTrees.has(pluginTreeKey) : !workspace?.collapsedProjects.has(id);
    const Icon = pluginRoute ? Puzzle : expanded ? FolderOpen : Folder;
    const Chevron = expanded ? ChevronDown : ChevronRight;
    const title = marker?.name ?? project.title;
    const expandLabel = `${expanded ? "折叠" : "展开"}${project.title}的原项目目录`;
    const children = nested ? [] : tree.children.get(id) ?? [];
    const sessions = tree.sessionsByProject.get(id) ?? [];
    const statuses = expanded ? [] : [id, ...children.map((child) => child.project_id)]
      .flatMap((key) => (tree.sessionsByProject.get(key) ?? []).flatMap((row) => sidebar.activity.get(sessionKey(row)) ?? []));
    const composeLabel = `在${project.title}中开始新对话`;
    return <li key={id} className="interactive-project">
      <div className="interactive-directory-row">
        {pluginRoute ? <button type="button" className="interactive-directory-icon" aria-expanded={expanded} title={expandLabel}
          aria-label={expandLabel} onClick={() => setExpandedPluginTrees((current) => {
            const next = new Set(current);
            if (next.has(pluginTreeKey)) next.delete(pluginTreeKey);
            else next.add(pluginTreeKey);
            return next;
          })}><Chevron size={15} aria-hidden="true" /></button> : null}
        <button type="button" className="interactive-directory-title interactive-project-title" aria-expanded={pluginRoute ? undefined : expanded}
          aria-current={pluginRoute && workspace?.projectPlugins.projectId === id ? "page" : undefined}
          aria-keyshortcuts="Shift+F10" title={project.directory_display_path ? `${title}\n${project.directory_display_path}` : title}
          onClick={() => pluginRoute ? workspace?.openProjectPlugin(project) : workspace?.toggleProject(id)}
          onContextMenu={(event) => openMenu(event, "project", id)}
          aria-label={title} aria-describedby={statuses.length > 0 ? `project-activity-${id}` : undefined}
          onKeyDown={(event) => openMenu(event, "project", id)}><Icon size={15} aria-hidden="true" /><span>{title}</span>
          <ActivityBadge id={`project-activity-${id}`} statuses={statuses} /></button>
        {project.capabilities.create_session && ordinaryProjects.has(id) ? <button type="button" className="interactive-directory-icon"
          disabled={!canEdit || workspace.managementLocked(projectTarget(project))}
          title={composeLabel} aria-label={composeLabel} onClick={() => workspace?.openCompose(project)}><Plus size={15} aria-hidden="true" /></button> : null}
      </div>
      {expanded && (children.length > 0 || sessions.length > 0) ? <ul aria-label={project.title}>
        {children.map((child) => projectRow(child, true))}{sessions.map((session) => sessionRow(session))}
      </ul> : null}
    </li>;
  }
  return <section className="next-workbench-sidebar" aria-label="对话工作台导航">
    <div className="next-new-conversation">
      <button type="button" disabled={!canEdit} onClick={() => workspace?.edit({ kind: "session-create", project: null })}><SquarePen size={16} aria-hidden="true" />新对话</button>
      <button type="button" disabled={!canEdit} title="新建项目" aria-label="新建项目" onClick={() => workspace?.edit({ kind: "project-create" })}><FolderPlus size={16} aria-hidden="true" /></button>
    </div>
    <button type="button" className="interactive-schedules-entry" disabled={workspace?.schedules.available !== true}
      aria-current={workspace?.schedules.isOpen ? "page" : undefined} title={workspace?.schedules.available ? "定时任务" : "定时任务未接入"}
      onClick={() => { setPluginsOpen(false); workspace?.schedules.show(); }}>
      <CalendarClock size={16} aria-hidden="true" /><span>定时任务</span>
    </button>
    <div className="interactive-plugin-heading">
    <button type="button" className="next-plugin interactive-plugin-toggle" aria-expanded={pluginsOpen} aria-controls={pluginsId}
      onClick={() => {
        workspace?.schedules.close();
        if (plugins === undefined && !pluginsOpen && pluginController?.catalog === null && !pluginController.loading) void pluginController.refresh();
        setPluginsOpen(!pluginsOpen);
      }}>
      <Puzzle size={16} aria-hidden="true" /><span>插件</span>{pluginsOpen ? <ChevronDown size={13} aria-hidden="true" /> : <ChevronRight size={13} aria-hidden="true" />}
    </button>
    {pluginController?.runtime !== undefined && <button type="button" className="next-plugin interactive-plugin-manage"
      title="插件管理" aria-label="插件管理" aria-current={pluginController.view?.kind === "manage" ? "page" : undefined}
      onClick={() => { workspace?.schedules.close(); setPluginsOpen(false); pluginController.open({ kind: "manage" }); }}>
      <Settings2 size={15} aria-hidden="true" />
    </button>}
    </div>
    <div id={pluginsId} className="interactive-plugin-list" hidden={!pluginsOpen}>
      <p>通用插件</p>
      {installedPlugins?.length ? installedPlugins.map((plugin) => <button type="button" className="interactive-directory-title" key={plugin.id}
        aria-current={plugin.selected ? "page" : undefined}
        onClick={() => { workspace?.schedules.close(); setPluginsOpen(false); plugin.open(); }}><Puzzle size={14} aria-hidden="true" /><span>{plugin.title}</span></button>)
        : <p>{pluginController?.loading ? "正在读取插件目录" : installedPlugins === undefined && pluginController?.runtime === undefined
          ? "插件目录未接入" : pluginController?.error && !pluginController.catalog ? "插件目录读取失败" : "暂无可用的插件页面"}</p>}
      {projectPluginRoots.length > 0 ? <>
        <p>易辰项目插件</p>
        <ul className="interactive-project-plugin-tree" aria-label="易辰项目插件">{projectPluginRoots.map((project) => projectRow(project))}</ul>
      </> : null}
    </div>
    {!ready ? <p className="next-workbench-sidebar__state">会话目录暂不可用</p> : <div className="interactive-directory">
      <header><strong>会话</strong><button type="button" className="interactive-directory-icon" title="刷新会话目录" aria-label="刷新会话目录"
        disabled={directory.loading} onClick={() => void workspace.refresh()}><RefreshCw size={15} /></button></header>
      {directory.loading ? <p role="status">正在读取会话目录</p> : null}
      {directory.error !== null ? <p role="alert">无法读取会话目录（{directory.error}）。</p> : null}
      {workspace.operationError !== null ? <p role="alert">{workspace.operationError}</p> : null}
      {workspace.projectArchives.error !== null && workspace.projectArchives.dialog === null ? <p role="alert">{workspace.projectArchives.error}</p> : null}
      {workspace.projectArchives.notice !== null ? <p role="status">{workspace.projectArchives.notice}</p> : null}
      {workspace.projectPlugins.error !== null && workspace.projectPlugins.dialog === null ? <p role="alert">{workspace.projectPlugins.error}</p> : null}
      {workspace.projectPlugins.notice !== null ? <p role="status">{workspace.projectPlugins.notice}</p> : null}
      {workspace.projectPlugins.projectId === null ? <ProjectPluginRecovery controller={workspace.projectPlugins} /> : null}
      {workspace.unknown && workspace.branchNotice === null ? <button type="button" className="interactive-directory-more" onClick={workspace.reconcile}>核对原操作</button> : null}
      {workspace.managementNotices.map((notice) => <div key={notice.key}>
        <p role="alert">{notice.text}</p>
        <button type="button" className="interactive-directory-more" disabled={notice.checking} onClick={notice.check}>立即核对</button>
        {notice.canRelease ? <button type="button" className="interactive-directory-more" onClick={notice.release}>已核对，解除锁定</button> : null}
      </div>)}
      {sidebar.saveError ? <p role="alert">未能保存会话置顶，请重试。</p> : null}
      {sidebar.pinnedSessions.length > 0 ? <div className="interactive-pinned-sessions">
        <p aria-hidden="true">置顶</p>
        <ul aria-label="置顶会话">{sidebar.pinnedSessions.map((session) => sessionRow(session, true))}</ul>
      </div> : null}
      {ordinaryRoots.length > 0 || tree.standalone.length > 0
        ? <ul aria-label="项目与会话">{ordinaryRoots.map((project) => projectRow(project))}{tree.standalone.map((session) => sessionRow(session))}</ul> : null}
      {!directory.loading && directory.error === null && ordinaryRoots.length === 0 && tree.standalone.length === 0 ? <p>暂无会话</p> : null}
      {directory.projectsNext !== null ? <button type="button" className="interactive-directory-more" disabled={directory.loading} onClick={() => void workspace.refresh("projects")}>更多项目</button> : null}
      {directory.sessionsNext !== null ? <button type="button" className="interactive-directory-more" disabled={directory.loading} onClick={() => void workspace.refresh("sessions")}>更多会话</button> : null}
    </div>}
    {copyError && <p role="alert">{copyError}</p>}
    {target !== null && canEdit && commands.length > 0 ? <ContextMenuLayer keyboardAnchor={target.anchor} onClose={closeMenu}
      state={{ x: target.x, y: target.y, label: menuProject?.title ?? menuSession?.title ?? "目录操作", commands }} /> : null}
  </section>;
}

function InteractiveComposePage({ localAvailable, dropTarget }: Readonly<{
  localAvailable: boolean; dropTarget: RefObject<HTMLDivElement | null>;
}>) {
  const workspace = useContext(WorkspaceContext);
  const active = localAvailable && workspace?.active === true && workspace.composeVisible && !workspace.schedules.isOpen;
  const read = workspace?.runtime.draftModelOptions;
  const [text, setText] = useState("");
  const [choice, setChoice] = useState<ConversationModelChoice>({ kind: "default" });
  const { catalog, message: catalogMessage, retry } = useInteractiveModelCatalog(active, read, workspace?.workspaceId ?? undefined);

  const canCreate = workspace !== null && composeTargetAvailable(workspace.compose, workspace.directory);
  const targetLocked = workspace !== null && workspace.managementLocked(projectTarget(workspace.compose.project));
  const hasDefault = resolveWorkbenchModel({ kind: "default" }, catalog) !== null;
  const canUseSelection = hasDefault || resolveWorkbenchModel(choice, catalog)?.model.officialCli === true;
  const canSend = active && canCreate && !targetLocked && !workspace.locked && !workspace.surfaceBlocked &&
    !workspace.directory.loading && workspace.directory.error === null && canUseSelection;
  const unavailableText = !localAvailable ? "此工作区不支持本机对话"
    : !active || read === undefined ? "工作台对话暂未接入"
      : catalogMessage ?? (workspace.unknown ? "创建结果未确认"
          : workspace.directory.error !== null ? "会话目录不可用" : targetLocked ? "项目管理操作结果未确认" : !canCreate ? "此项目不可创建会话"
            : !canUseSelection ? "工作台默认对话模型未配置或不可用" : null);
  function send(input: InteractiveConversationInput) {
    const model = resolveWorkbenchModel(choice, catalog);
    if (!canSend || input.attachmentIds.length !== 0 || model === null || model.modelRef !== input.modelRef) return;
    workspace?.sendCompose({ text: input.text, choice, modelRef: model.model.modelRef });
  }
  return <>
    <div className="next-workbench-empty"><SquarePen size={25} aria-hidden="true" /><h1>新对话</h1></div>
    {retry ? <button type="button" className="interactive-session__control" onClick={retry}>重新读取模型目录</button> : null}
    <InteractiveConversationComposer value={text} onChange={setText} catalog={catalog} choice={choice} onSelectModel={setChoice}
      filesUnavailableText={workspace?.compose.project
        ? "请先在项目中选择或新建会话，再添加附件。"
        : "请先在侧栏选择会话或点「新对话」创建会话，再添加附件。"}
      unavailableText={unavailableText} sending={workspace?.creating === true}
      dropTarget={dropTarget} shortcutActive={active}
      autoFocus={workspace?.compose.project != null} {...(canSend ? { onSend: send } : {})} />
  </>;
}

function ProjectFolderInfo({ project }: Readonly<{ project: InteractiveProject }>) {
  const folders = project.directories?.length ? project.directories.map((item) => ({ key: item.grant_ref, path: item.display_path }))
    : project.has_directory && project.directory_display_path ? [{ key: "legacy", path: project.directory_display_path }] : [];
  return <section className="interactive-inspector__section" aria-label="已授权文件夹列表">
    <h3>已授权文件夹列表</h3>
    <p>{project.title} · {folders.length} 个可查看的文件夹</p>
    {folders.length > 0 ? <ul>{folders.map((entry) => <li key={entry.key}><code>{entry.path ?? "路径不可用"}</code></li>)}</ul> : null}
  </section>;
}

export async function observedSidebar(root: RefObject<HTMLDivElement | null>, view: ConversationInspectorView | null,
  current: () => boolean): Promise<SidebarDisposition | null> {
  for (let attempt = 0; attempt < 6; attempt++) {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    if (!current() || root.current === null) return null;
    const body = root.current.querySelector(".unified-conversation__inspect-body");
    if (view === null ? body === null : body?.getAttribute("data-view") === view) return "applied";
  }
  return null;
}

export function InteractiveWorkbenchPage({ localAvailable, presentationOwnerId = null, userAvatar, renderFiles, renderBrowser, onOpenExternalCliSettings }: Readonly<{
  localAvailable: boolean;
  presentationOwnerId?: string | null;
  userAvatar?: ReactNode;
  renderFiles?: (session: Session, active: boolean) => ReactNode;
  renderBrowser?: (session: Session["session"], active: boolean) => ReactNode;
  onOpenExternalCliSettings?: (() => void) | undefined;
}>) {
  const workspace = useContext(WorkspaceContext);
  const selected = workspace?.active ? workspace.selected : null;
  const selectedDirectoryLocked = selected !== null && workspace?.managementLocked(sessionTarget(selected)) === true;
  const schedulesOpen = workspace?.schedules.isOpen === true;
  const composeProject = workspace?.active ? workspace.compose.project : null;
  const title = selected?.title ?? (composeProject === null ? "新对话" : `${composeProject.title} / 新对话`);
  const selectedKey = selected === null ? "" : sessionKey(selected);
  const branchMenu = useMemo(() => selected !== null && workspace?.directory.error === null && workspace.workspaceId === selected.session.source_workspace_id
    ? branchNavigation(selected, workspace.directory.sessions, workspace.branchLinks, workspace.directory.sessionsNext !== null)
    : null, [selected, workspace?.workspaceId, workspace?.directory, workspace?.branchLinks]);
  const selectedScope = useMemo(() => selected === null ? null : interactiveScopeOf(selected), [selected?.project_id, selected?.session.conversation_id]);
  const selectedProject = selected === null || selected.logical_project ? undefined :
    workspace?.directory.projects.find((project) => project.project_id === selected.project_id);
  const infoProject = selected === null
    ? workspace?.directory.projects.find((project) => project.project_id === (composeProject?.project_id ?? workspace.folderInfoProjectId))
    : selectedProject;
  const projectPath = selectedProject?.has_directory ? selectedProject.directory_display_path : null;
  const layoutRoot = useRef<HTMLDivElement>(null);
  const workbenchBody = useRef<HTMLDivElement>(null);
  const [savedInspector] = useState(() => presentationOwnerId === null ? null : workbenchPresentationStorage.load(presentationOwnerId).inspector);
  const conversationLayout = workspace?.active === true && workspace.projectPlugins.projectId === null &&
    (workspace.plugins.view === null || schedulesOpen);
  const inspector = useConversationInspector(layoutRoot, conversationLayout, 420, 760, 0, true,
    presentationOwnerId === null ? undefined : { saved: savedInspector, save: (value: ConversationInspectorPresentation) => {
      workbenchPresentationStorage.save(presentationOwnerId, { inspector: value });
    } });
  const previewSuppressed = useRef(false);
  const documentTarget = useMemo<ChatDocumentTarget | null>(() => selected === null ? null : ({
    authority: "workbench", project_id: selected.project_id, conversation_id: selected.session.conversation_id,
    owner_epoch: selected.owner_epoch,
  }), [selected?.project_id, selected?.session.conversation_id, selected?.owner_epoch]);
  const sidebarTarget = useMemo<SidebarTarget | null>(() => selectedScope === null || selected === null ? null
    : { ...selectedScope, owner_epoch: selected.owner_epoch }, [selectedScope, selected?.owner_epoch]);
  const [attachmentPreview, setAttachmentPreview] = useState<Readonly<{
    key: string; id: string; stamp: number; onDisplay?: (loaded: boolean) => void;
  }> | null>(null);
  const [viewRequest, setViewRequest] = useState<Readonly<{ key: string; request: ConversationInspectorRequest }> | null>(null);
  const requestStamp = useRef(0);
  const [fileSource, setFileSource] = useState<"attachments" | "local">("attachments");
  const requestedAttachment = attachmentPreview?.key === selectedKey ? attachmentPreview : null;
  const previewState = selected === null ? null : workspace?.sessionState(selected);
  const requestedView = viewRequest?.key === selectedKey ? viewRequest.request : undefined;
  const [inspectorData, setInspectorData] = useState<Readonly<{ key: string; value: InteractiveInspectorProjection }> | null>(null);
  const projectInspector = useCallback((value: InteractiveInspectorProjection | null) => setInspectorData((current) =>
    value === null ? current?.key === selectedKey ? null : current : { key: selectedKey, value }), [selectedKey]);
  const projection = inspectorData?.key === selectedKey ? inspectorData.value : null;
  const inspectorRuntime = workspace?.runtime.inspector;
  const revealInspector = inspector.reveal;
  const openView = useCallback((id: ConversationInspectorView, attachmentId?: string, onDisplay?: (loaded: boolean) => void) => {
    const stamp = ++requestStamp.current;
    if (id === "files" && attachmentId !== undefined) {
      setFileSource("attachments");
      previewState?.update((current) => ({ ...current, attachments: { ...current.attachments, previewId: attachmentId } }));
      setAttachmentPreview({ key: selectedKey, id: attachmentId, stamp, ...(onDisplay === undefined ? {} : { onDisplay }) });
    }
    setViewRequest({ key: selectedKey, request: { id, stamp } });
    revealInspector();
    return stamp;
  }, [selectedKey, revealInspector, previewState]);
  const openAttachment = useCallback((id: string) => { openView("files", id); }, [openView]);
  useInteractivePresentation(workspace?.runtime.presentation, sidebarTarget, localAvailable && workspace?.active === true &&
    workspace.composeVisible && !workspace.surfaceBlocked && !schedulesOpen && workspace.plugins.view === null && workspace.projectPlugins.projectId === null,
  async (intent, currentProjection) => {
    const current = () => currentProjection() && layoutRoot.current?.closest('[inert], [aria-hidden="true"]') === null;
    if (!current() || layoutRoot.current === null || workspace === null) return null;
    if (intent.action === "sidebar_hide") {
      previewSuppressed.current = true;
      inspector.conceal();
      return observedSidebar(layoutRoot, null, current);
    }
    if (intent.action === "sidebar_show") {
      if (intent.view === "browser" && !(renderBrowser ?? workspace.renderBrowser)) return "blocked";
      if (intent.view === "files" && workspace.attachmentRuntime === null && renderFiles === undefined) return "blocked";
      if (intent.view === "files") setFileSource("attachments");
      const stamp = openView(intent.view);
      try { return await observedSidebar(layoutRoot, intent.view, current); }
      finally { setViewRequest((value) => value?.request.stamp === stamp ? null : value); }
    }
    if (workspace.attachmentRuntime === null) return "blocked";
    const display = new Promise<SidebarDisposition | null>((resolve) => {
      const timer = window.setTimeout(() => resolve(null), 6_000);
      openView("files", intent.attachment_id, (loaded) => {
        window.clearTimeout(timer);
        resolve(current() ? loaded ? "applied" : "blocked" : null);
      });
    });
    const stamp = requestStamp.current;
    try { return await display; }
    finally {
      setViewRequest((value) => value?.request.stamp === stamp ? null : value);
      setAttachmentPreview((value) => value?.stamp === stamp ? null : value);
    }
  });
  const [activity, setActivity] = useState({ key: "", revision: 0 });
  const notifyActivity = useCallback((revision: number) => setActivity((current) =>
    current.key === selectedKey && current.revision >= revision ? current : { key: selectedKey, revision }), [selectedKey]);
  const hasAgentCalls = useMemo(() => [...(projection?.toolNames.values() ?? [])].includes(interactiveAgentToolRef), [projection?.toolNames]);
  const agents = useInteractiveAgentActivity({ runtime: workspace?.runtime, scope: selectedScope,
    revision: activity.key === selectedKey ? activity.revision : 0,
    enabled: selectedScope !== null && !schedulesOpen && projection?.coverage !== "unavailable" && (hasAgentCalls || inspector.open) });
  const openAgents = useCallback(() => {
    openView("info");
    requestAnimationFrame(() => layoutRoot.current?.querySelector(".interactive-agent-activity")?.scrollIntoView({ block: "nearest" }));
  }, [openView]);
  if (workspace?.active && workspace.projectPlugins.projectId !== null) {
    const projectId = workspace.projectPlugins.projectId;
    const project = workspace.directory.projects.find((entry) => entry.project_id === projectId);
    return <section className="next-workbench" aria-label="对话工作台" data-workbench-overlay-open={workspace.surfaceBlocked}>
      <ProjectPluginPage key={projectId} projectId={projectId} controller={workspace.projectPlugins}
        project={project} edit={workspace.editProjectPlugin} conversationRuntime={workspace.runtime} workspaceId={workspace.workspaceId}
        externalBusy={workspace.locked || workspace.surfaceBlocked || workspace.managementLocked(projectTarget(project))}
        deleteBlocked={workspace.managementLocked(projectTarget(project), true)}
        setFolders={p => workspace.edit({ kind: "project-folders", project: p })}
        {...(workspace.projectArchives.available ? { exportArchive: workspace.exportProjectPlugin } : {})}
        {...(workspace.projectArchives.inspectSkill ? { inspectArchivedSkill: workspace.projectArchives.inspectSkill } : {})} />
    </section>;
  }
  if (workspace?.active && workspace.plugins.view !== null && !schedulesOpen) {
    return <section className="next-workbench" aria-label="对话工作台" data-workbench-overlay-open={workspace.surfaceBlocked}>
      <InteractivePluginPanel controller={workspace.plugins} scope={selectedScope} scopeIdentity={selectedKey} conversationTitle={selected?.title ?? null}
        onOpenExternalCliSettings={onOpenExternalCliSettings}
        {...(workspace.projectManagement === undefined ? {} : { projectManagement: workspace.projectManagement })} />
    </section>;
  }
  const openLink = workspace?.openLink ?? null;
  const targets: React.ContextType<typeof ConversationTargets> =
    !localAvailable || !workspace?.active || workspace.surfaceBlocked || schedulesOpen || selected === null || selectedScope === null
      ? null : {
        openConversation: (_target, link) => workspace.selectLinkedSession(link),
        ...(workspace.locked ? {} : { openNewConversation: () => workspace.openCompose(null) }),
        ...(openLink === null ? {} : { openLink: (url) => { openView("browser"); return openLink(selected.session, url); } }),
        ...(workspace.attachmentRuntime === null || !hasNativeBrowserRuntime() ? {} : {
          fileAction: (attachment, action) => attachment.kind === "workbench"
            ? actOnWorkbenchAttachment(selectedScope, attachment.id, action) : Promise.reject(new Error("Conversation attachment scope mismatch")),
        }),
      };
  return <ConversationTargets.Provider value={targets}><section className="next-workbench" aria-label="对话工作台" data-workbench-overlay-open={workspace?.surfaceBlocked === true}>
    {workspace?.active ? <InteractiveSchedulesPage controller={workspace.schedules} directory={workspace.scheduleDirectory} /> : null}
    <div className="interactive-workbench-layout interactive-schedules-conversation" hidden={schedulesOpen} ref={layoutRoot} data-compact={inspector.compact} data-inspector={inspector.open}
      style={{ "--unified-right-width": `${inspector.width}px` } as CSSProperties}>
      <div className="interactive-workbench-main">
        <div className="next-page-header">
          {workspace?.active && (selected !== null || composeProject !== null) ? <button type="button" className="interactive-workbench-home"
            title="返回空白对话" disabled={workspace.locked} onClick={() => workspace.openCompose(null)}>对话工作台</button> : <span>对话工作台</span>}
          <ChevronRight size={13} aria-hidden="true" /><strong title={title}>{title}</strong>
          {branchMenu && workspace ? <BranchPicker location="header" choices={branchMenu.related} select={workspace.selectBranch}
            loadMore={() => void workspace.refresh("sessions")} disabled={workspace.locked || workspace.directory.loading || workspace.branchRead === "reading"} /> : null}
          {documentTarget !== null && selected !== null && workspace?.documents ? <ChatLocalDocument
            key={selectedKey} controller={workspace.documents}
            binding={{ key: conversationSessionKey(selected.session), target: documentTarget,
              active: workspace.active && !workspace.surfaceBlocked && !schedulesOpen,
              canReveal: () => canAutoRevealChatDocument(inspector.compact,
                previewSuppressed.current || (!inspector.open && savedInspector?.open === false),
                layoutRoot.current?.querySelector('[data-view="files"], [data-view="timeline"]') != null),
              reveal: () => openView("browser"),
            }} /> : null}
          {workspace?.active && selected !== null && (renderBrowser ?? workspace.renderBrowser) ? <button type="button"
            className="interactive-session__control interactive-inspector-toggle" aria-label="会话浏览器" title="会话浏览器"
            onClick={() => { previewSuppressed.current = false; openView("browser"); }}>
            <Globe size={16} aria-hidden="true" />
          </button> : null}
          {workspace?.active && selected !== null ? <button type="button" className="interactive-session__control interactive-inspector-toggle"
            aria-label="查看智能体活动" title="查看智能体活动" onClick={openAgents}><Bot size={16} aria-hidden="true" /></button> : null}
          {workspace?.active ? <button type="button" className="interactive-session__control interactive-inspector-toggle"
            aria-label="会话侧栏" title="会话侧栏" aria-pressed={inspector.open} onClick={() => {
              if (inspector.open) previewSuppressed.current = true;
              inspector.toggle();
            }}><PanelRight size={17} aria-hidden="true" /></button> : null}
        </div>
        <div className="next-workbench-body" ref={workbenchBody}>
          {workspace?.branchRead === "reading" ? <div className="interactive-branch-notice" role="status">正在打开分支…</div>
            : workspace?.branchRead === "unavailable" ? <div className="interactive-branch-notice" role="alert">暂时无法核对这个分支，未切换会话。</div> : null}
          {workspace?.active && workspace.branchNotice ? <div className="interactive-branch-notice">
            <p role="alert">{workspace.branchNotice.error}</p>
            {workspace.branchNotice.unknown ? <>
              <button type="button" className="interactive-session__control" disabled={workspace.branchNotice.busy} onClick={workspace.reconcile}>核对原操作</button>
              <button type="button" className="interactive-session__control" disabled={workspace.branchNotice.busy} onClick={workspace.branchNotice.retry}>继续创建原分支</button>
            </> : null}
          </div> : null}
          {workspace !== null && workspace.active && selected !== null ?
            <InteractiveSession key={selectedKey} session={selected} runtime={workspace.runtime} state={workspace.sessionState(selected)} active={!schedulesOpen}
              directoryWriteLocked={selectedDirectoryLocked}
              {...(!localAvailable || workspace.locked || workspace.surfaceBlocked ? {} : { onOpenNewConversation: () => workspace.openCompose(null) })}
              {...(workspace.voiceRuntime === null ? {} : { voiceRuntime: workspace.voiceRuntime })}
              userAvatar={userAvatar} onAgentActivity={notifyActivity}
              onInspectorProjection={projectInspector}
              agents={agents.children} onOpenAgents={openAgents}
              onSiblingCreated={(sequence) => workspace.siblingCreated(selected, sequence)}
              {...(selected.can_branch !== true ? {} : { onBranch: (boundary: InteractiveSummaryBoundary) => workspace.branch(selected, boundary),
                branchPending: workspace.branchPending,
                ...(branchMenu === null ? {} : { renderBranchChoices: (point: InteractiveSummaryBoundary) =>
                  <BranchPicker location="answer" choices={branchMenu.fromAnswer(point)} select={workspace.selectBranch}
                    loadMore={() => void workspace.refresh("sessions")} disabled={workspace.locked || workspace.directory.loading || workspace.branchRead === "reading"} /> }),
                ...(workspace.branchDisabledReason === undefined ? {} : { branchDisabledReason: workspace.branchDisabledReason }) })}
              {...(workspace.attachmentRuntime === null ? {} : {
                attachmentRuntime: workspace.attachmentRuntime,
                onOpenAttachment: openAttachment,
              })}
              {...(!selected.capabilities.rename || selectedDirectoryLocked || workspace.locked || workspace.directory.loading ? {}
                : { onChangePermission: () => workspace.edit({ kind: "session-policy", session: selected }) })} />
            : <InteractiveComposePage key={workspace?.compose.key ?? 0} localAvailable={localAvailable} dropTarget={workbenchBody} />}
        </div>
      </div>
      <ConversationInspector root={layoutRoot} layout={{ ...inspector, close: () => {
        previewSuppressed.current = true;
        inspector.close();
      } }} visible={inspector.open} optionalTabs timeline
        {...(requestedView === undefined ? {} : { requestedView })} render={(view) => {
        if (!workspace?.active || selected === null || selectedScope === null) {
          return view === "info" && infoProject !== undefined ? <ProjectFolderInfo project={infoProject} /> : <p>未选择会话</p>;
        }
        if (view === "files") return <>
          {workspace.nativeFilesAvailable ? <div className="unified-conversation__tabs" aria-label="文件来源">
            <button type="button" aria-pressed={fileSource === "attachments"} onClick={() => setFileSource("attachments")}>会话附件</button>
            <button type="button" aria-pressed={fileSource === "local"} onClick={() => setFileSource("local")}>本机文件</button>
          </div> : null}
          {fileSource === "local" && workspace.nativeFilesAvailable ? <ConversationLocalFiles key={selectedKey}
            {...(projectPath ? { initialProjectPath: projectPath } : {})} />
            : workspace.attachmentRuntime === null
              ? renderFiles?.(selected, true) ?? <p role="status">本环境未接入会话文件视图</p>
              : <InteractiveAttachmentFiles key={selectedKey} runtime={workspace.attachmentRuntime} scope={selectedScope}
                state={workspace.sessionState(selected)} requested={requestedAttachment} />}
        </>;
        if (view === "browser") return (renderBrowser ?? workspace.renderBrowser)?.(selected.session, true) ?? <p role="status">本环境未接入原生会话浏览器</p>;
        if (view === "timeline") return <InteractiveTimeline key={selectedKey} projection={projection} onToolOpened={() => {
          if (inspector.compact) inspector.close();
        }} />;
        return <div className="interactive-inspector__info" key={selectedKey}>
          <InteractiveUsageSummary projection={projection} />
          {projection?.coverage === "unavailable" ? null : <>
            {projection?.plan === undefined ? null : <section className="interactive-inspector__section" aria-label="本轮规划">
              <details>
                <summary>本轮规划</summary>
                <pre className="interactive-inspector__plan">{projection.plan.text}</pre>
                <button type="button" className="interactive-session__control" onClick={() => {
                  if (projection.plan && projection.openRecord(projection.plan.rowKey) && inspector.compact) inspector.close();
                }}><ExternalLink size={14} aria-hidden="true" />查看原消息</button>
              </details>
            </section>}
            {inspectorRuntime === undefined || selected.logical_project ? null :
              <InteractiveProjectUsagePanel runtime={inspectorRuntime} projectId={selected.project_id} />}
            <InteractiveAgentActivity activity={agents} />
          </>}
          {inspectorRuntime === undefined ? null : <InteractiveBackups runtime={inspectorRuntime} scope={selectedScope}
            state={workspace.sessionState(selected)} />}
          {infoProject === undefined ? null : <ProjectFolderInfo project={infoProject} />}
        </div>;
      }} />
    </div>
  </section></ConversationTargets.Provider>;
}
