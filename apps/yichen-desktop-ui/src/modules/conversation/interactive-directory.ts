import type { InteractiveEvent, InteractiveProject, InteractiveSession } from "../../platform/interactive-conversation-runtime.js";

export function siblingCreationSequence(events: readonly InteractiveEvent[]): number {
  let latest = 0;
  for (const event of events) {
    if (event.kind === "tool.state" && event.payload.state === "completed" &&
      event.payload.descriptor_ref === "workbench.common.conversation-create-sibling.v1") latest = Math.max(latest, event.sequence);
  }
  return latest;
}

export function interactiveProjectTree(projects: readonly InteractiveProject[], sessions: readonly InteractiveSession[]) {
  const roots = projects.filter((project) => project.parent_project_id === null);
  const rootIds = new Set(roots.map((project) => project.project_id));
  const children = new Map<string, InteractiveProject[]>();
  const sessionsByProject = new Map<string, InteractiveSession[]>();
  const standalone: InteractiveSession[] = [];
  const visibleIds = new Set(rootIds);
  for (const project of projects) {
    if (project.parent_project_id === null || !rootIds.has(project.parent_project_id)) continue;
    const siblings = children.get(project.parent_project_id) ?? [];
    siblings.push(project);
    children.set(project.parent_project_id, siblings);
    visibleIds.add(project.project_id);
  }
  for (const session of sessions) {
    if (session.state !== "open") continue;
    if (session.logical_project) { standalone.push(session); continue; }
    if (!visibleIds.has(session.project_id)) continue;
    const rows = sessionsByProject.get(session.project_id) ?? [];
    rows.push(session);
    sessionsByProject.set(session.project_id, rows);
  }
  return { roots, children, sessionsByProject, standalone };
}
