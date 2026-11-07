import { advance, answerCheckpoint, chooseChoice, createSession, maxRevealBoundary, setRevealBoundary, skipCheckpoint } from "./player.js";
import { conditionMatches, getPlayerView } from "./selectors.js";
import { getRecordIndex } from "./records.js";
import type { Condition, ReadingPackage, ReadingSession, ValidationIssue } from "./types.js";

export const READING_GRAPH_STATE_LIMIT = 4096;
export interface ReadingGraphContext {
  initialSession?: ReadingSession;
  maximumRevealBoundary?: number;
  ignoreUnreachableSceneIds?: ReadonlySet<string>;
  requiredUnitIds?: ReadonlySet<string>;
}

function stateKey(session: ReadingSession): string {
  return JSON.stringify([session.worldId, session.sceneId, session.routeId, session.revealBoundary,
    [...new Set(session.readSceneIds)].sort(), [...new Set(session.choices.map(choice => choice.choiceId))].sort(),
    [...new Map(session.attempts.map(attempt => [attempt.checkpointId, attempt.optionId])).entries()].sort(([a], [b]) => a.localeCompare(b, "en"))]);
}

function atSceneEnd(pkg: ReadingPackage, session: ReadingSession): ReadingSession {
  const scene = pkg.scenes.find(row => row.id === session.sceneId);
  const choices = [...new Map(session.choices.map(choice => [choice.choiceId, choice])).values()];
  const attempts = [...new Map(session.attempts.map(attempt => [attempt.checkpointId, attempt])).values()];
  return { ...session, beatIndex: Math.max(0, (scene?.beats.length ?? 1) - 1), choices, attempts };
}

/** A bounded proof over actual player actions, not just unconditional edges. */
export function validatePlayableGraph(pkg: ReadingPackage, stateLimit = READING_GRAPH_STATE_LIMIT, context: ReadingGraphContext = {}): { issues: ValidationIssue[]; statesExamined: number } {
  const issues: ValidationIssue[] = [];
  const add = (code: string, fieldRef: string, message: string) => { if (issues.length < 200) issues.push({ code, fieldRef, message }); };
  if (!Number.isSafeInteger(stateLimit) || stateLimit < 1 || stateLimit > READING_GRAPH_STATE_LIMIT) throw new Error("reading_graph.invalid_budget");
  let statesExamined = 0;
  const maximum = context.maximumRevealBoundary ?? maxRevealBoundary(pkg);
  if (!Number.isSafeInteger(maximum) || maximum < 0 || maximum > maxRevealBoundary(pkg)) throw new Error("reading_graph.invalid_reveal_boundary");
  const thresholds = new Set([0, maximum]);
  for (const record of getRecordIndex(pkg).values()) if (record.visibility) thresholds.add(record.visibility.minReveal);
  const conditionLevels = (condition: Condition): void => {
    if (condition.kind === "spoiler_reached" && condition.boundary <= maximum) thresholds.add(condition.boundary);
    if (condition.kind === "all" || condition.kind === "any") for (const child of condition.conditions) conditionLevels(child);
    if (condition.kind === "not") conditionLevels(condition.condition);
  };
  for (const scene of pkg.scenes) conditionLevels(scene.entryCondition);
  for (const choice of pkg.choices) conditionLevels(choice.condition);
  const levels = [...thresholds].filter(level => level <= maximum).sort((a, b) => a - b);
  let seed: ReadingSession;
  try { seed = context.initialSession ?? createSession(pkg); }
  catch { return { issues: [{ code: "graph.entry_unavailable", fieldRef: "meta.worlds", message: "世界入口在初始合法状态不可进入。" }], statesExamined }; }
  for (const world of pkg.meta.worlds) {
    const entry = pkg.scenes.find(scene => scene.id === world.entrySceneId);
    if (!entry) { add("graph.entry_unavailable", world.id, "世界入口场景不存在。"); continue; }
    const start = atSceneEnd(pkg, { ...seed, worldId: world.id, routeId: entry.routeId, sceneId: entry.id, unitId: entry.unitId,
      revealBoundary: context.initialSession ? Math.min(context.initialSession.revealBoundary, maximum) : pkg.meta.mode === "novel" ? entry.visibility.minReveal : maximum,
      choices: context.initialSession?.choices ?? [], readSceneIds: context.initialSession?.readSceneIds ?? [], attempts: context.initialSession?.attempts ?? [] });
    if (!conditionMatches(entry.entryCondition, start)) { add("graph.entry_unavailable", entry.id, "世界入口条件在初始状态不成立。"); continue; }
    const queue = [start];
    const visited = new Set<string>(); const queued = new Set([stateKey(start)]);
    const reverse = new Map<string, Set<string>>(); const terminal = new Set<string>(); const scenesReached = new Set<string>();
    for (let cursor = 0; cursor < queue.length; cursor++) {
      const session = queue.at(cursor)!; const key = stateKey(session);
      if (visited.has(key)) continue;
      if (++statesExamined > stateLimit) { add("graph.state_limit", world.id, "条件状态超过有界验证预算，不能据无条件拓扑宣称可执行；需简化分支或明确验证范围。"); return { issues, statesExamined }; }
      visited.add(key);
      const enqueue = (next: ReadingSession) => {
        const candidate = atSceneEnd(pkg, next); const targetKey = stateKey(candidate);
        const predecessors = reverse.get(targetKey) ?? new Set<string>(); predecessors.add(key); reverse.set(targetKey, predecessors);
        if (!queued.has(targetKey)) { queued.add(targetKey); queue.push(candidate); }
      };
      const view = getPlayerView(pkg, session);
      if (!view.scene || !view.beat) { add("graph.entry_unavailable", session.sceneId, "可达场景被世界、路线、披露或依赖过滤，无法播放。"); continue; }
      scenesReached.add(view.scene.id);
      // Raising disclosure is a separate, explicit user action, never automatic story progress.
      let canRaiseDisclosure = false;
      if (pkg.meta.mode === "novel") for (const level of levels) if (level > session.revealBoundary) {
        const result = setRevealBoundary(pkg, session, level);
        if (result.changed) { canRaiseDisclosure = true; enqueue(result.session); }
      }
      if (view.ended) {
        terminal.add(key);
        const readUnits = new Set([...session.readSceneIds, session.sceneId].map(id => pkg.scenes.find(scene => scene.id === id)?.unitId));
        if (pkg.units.some(unit => unit.worldId === world.id && (context.requiredUnitIds ? context.requiredUnitIds.has(unit.id) : unit.required) && !readUnits.has(unit.id))) add("graph.required_unit_skipped", view.scene.id, "完整结尾的实际阅读路径跳过了声明必读的单元。");
        continue;
      }
      const checkpoint = pkg.checkpoints.find(row => row.id === view.scene?.checkpointId);
      if (checkpoint && !session.attempts.some(attempt => attempt.checkpointId === checkpoint.id)) {
        for (const option of checkpoint.options) { const result = answerCheckpoint(pkg, session, checkpoint.id, option.id); if (result.changed) enqueue(result.session); }
        const skipped = skipCheckpoint(pkg, session, checkpoint.id); if (skipped.changed) enqueue(skipped.session);
        continue;
      }
      if (view.scene.choiceGroupId) {
        if (!view.choices.some(choice => choice.condition.kind === "always")) add("graph.choice_fallback", view.scene.id, "每个可达的非结束选择组必须有当前可进入的无条件继续或返回选项。");
        for (const choice of view.choices) { const result = chooseChoice(pkg, session, choice.id); if (result.changed) enqueue(result.session); else add("graph.choice_locked", choice.id, "可见选项在实际选择后仍无法进入目标。"); }
        continue;
      }
      const result = advance(pkg, session);
      if (result.changed) enqueue(result.session);
      else if (!canRaiseDisclosure) add("graph.condition_dead_end", view.scene.id, "实际前进状态没有可用后继；入口条件、选择历史与披露范围不相容。");
    }
    for (const scene of pkg.scenes) if (scene.worldId === world.id && !context.ignoreUnreachableSceneIds?.has(scene.id) && !scenesReached.has(scene.id)) add("graph.condition_unreachable", scene.id, "场景虽在静态图中连通，但无法在实际条件和披露状态下到达。");
    const reachesEnd = new Set(terminal); const work = [...terminal];
    for (let cursor = 0; cursor < work.length; cursor++) for (const prior of reverse.get(work.at(cursor)!) ?? []) if (!reachesEnd.has(prior)) { reachesEnd.add(prior); work.push(prior); }
    if ([...visited].some(key => !reachesEnd.has(key))) add("graph.condition_trap", world.id, "存在已可达但不能抵达完整结尾的条件状态。");
  }
  return { issues, statesExamined };
}
