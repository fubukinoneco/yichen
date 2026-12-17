import { GitBranch } from "lucide-react";
import type {
  InteractiveSession,
  InteractiveSummaryBoundary,
} from "../../platform/interactive-conversation-runtime.js";
import {
  type WorkbenchBranchBookmark,
  workbenchSessionPinKey,
} from "../../platform/workbench-presentation-storage.js";

export const branchSessionKey = (s: InteractiveSession) =>
  workbenchSessionPinKey({
    project_id: s.project_id,
    conversation_id: s.session.conversation_id,
    owner_epoch: s.owner_epoch,
  });
const pointKey = (point: InteractiveSummaryBoundary) =>
  [point.turn_id, point.turn_epoch, point.final_item_id].join("/");
type Choice = Readonly<{
  session: InteractiveSession;
  relation: "原会话" | "同一回答的分支" | "派生分支";
}>;
type Choices = Readonly<{ options: readonly Choice[]; more: boolean }>;

export function branchNavigation(
  current: InteractiveSession,
  directory: readonly InteractiveSession[],
  links: readonly WorkbenchBranchBookmark[],
  directoryHasMore: boolean,
) {
  const workspace = current.session.source_workspace_id;
  const currentKey = branchSessionKey(current);
  const visible = new Map(
    directory
      .filter(
        (s) =>
          s.state === "open" && s.session.source_workspace_id === workspace,
      )
      .map((s) => [branchSessionKey(s), s] as const),
  );
  const empty: Choices = { options: [], more: false };
  const at = new Map<string, Choices>();
  const all: Choice[] = [];
  const seen = new Set([currentKey]);
  let more = false;
  if (
    current.can_branch === true &&
    !visible.has(currentKey) &&
    directoryHasMore
  ) {
    // A just-opened session may be past the loaded prefix. Offer paging, not cached identities.
    for (const link of links) {
      if (workbenchSessionPinKey(link.source) === currentKey) {
        at.set(pointKey(link.point), { options: [], more: true });
        more = true;
      } else if (workbenchSessionPinKey(link.child) === currentKey) more = true;
    }
  } else if (
    current.can_branch === true &&
    visible.get(currentKey)?.can_branch === true
  ) {
    const parent = links.find(
      (link) => workbenchSessionPinKey(link.child) === currentKey,
    );
    const originKey = parent ? workbenchSessionPinKey(parent.source) : null;
    const add = (key: string, relation: Choice["relation"]) => {
      const item = visible.get(key);
      if (item === undefined) {
        more ||= directoryHasMore;
        return;
      }
      if (seen.has(key)) return;
      seen.add(key);
      all.push({ session: item, relation });
    };
    if (originKey !== null) add(originKey, "原会话");
    for (const link of links) {
      const source = workbenchSessionPinKey(link.source),
        child = workbenchSessionPinKey(link.child);
      if (source === currentKey) {
        const point = pointKey(link.point);
        const group = at.get(point) ?? empty;
        const target = visible.get(child);
        if (target && !seen.has(child))
          at.set(point, {
            options: [
              ...group.options,
              { session: target, relation: "派生分支" },
            ],
            more: group.more,
          });
        else if (!target && directoryHasMore)
          at.set(point, { ...group, more: true });
        add(child, "派生分支");
      } else if (
        parent &&
        source === originKey &&
        visible.has(source) &&
        pointKey(parent.point) === pointKey(link.point)
      ) {
        add(child, "同一回答的分支");
      }
    }
  }
  return {
    related: { options: all, more },
    fromAnswer: (point: InteractiveSummaryBoundary) =>
      at.get(pointKey(point)) ?? empty,
  };
}

export function BranchPicker({
  choices,
  location,
  select,
  loadMore,
  disabled,
}: Readonly<{
  choices: Choices;
  location: "header" | "answer";
  select: (session: InteractiveSession) => void;
  loadMore: () => void;
  disabled: boolean;
}>) {
  if (!choices.options.length && !choices.more) return null;
  const label = location === "header" ? "切换会话分支" : "选择这条回答的分支";
  const titles = new Map<string, number>();
  const rank = { 原会话: 0, 同一回答的分支: 1, 派生分支: 2 } as const;
  const options = [...choices.options].sort(
    (a, b) =>
      rank[a.relation] - rank[b.relation] ||
      a.session.created_at_unix_ms - b.session.created_at_unix_ms ||
      branchSessionKey(a.session).localeCompare(branchSessionKey(b.session)),
  );
  return (
    <label className="interactive-branch-picker" title={label}>
      {location === "header" ? (
        <GitBranch size={14} aria-hidden="true" />
      ) : null}
      <select
        aria-label={label}
        value=""
        disabled={disabled}
        onChange={(event) => {
          const value = event.currentTarget.value;
          if (value === "more" && choices.more) {
            loadMore();
            return;
          }
          const entry = choices.options.find(
            ({ session }) => branchSessionKey(session) === value,
          );
          if (entry) select(entry.session);
        }}
      >
        <option value="">
          {location === "header" ? "会话分支" : "已有分支"}
        </option>
        {options.map(({ session, relation }) => {
          const key = branchSessionKey(session);
          const count = (titles.get(relation) ?? 0) + 1;
          titles.set(relation, count);
          return (
            <option key={key} value={key}>
              {relation}
              {relation === "原会话" ? "" : ` ${count}`}：{session.title}
            </option>
          );
        })}
        {choices.more ? <option value="more">载入更多会话</option> : null}
      </select>
    </label>
  );
}
