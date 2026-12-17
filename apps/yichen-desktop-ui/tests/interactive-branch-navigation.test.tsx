import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import {
  branchNavigation,
  branchSessionKey,
} from "../src/modules/conversation/interactive-branch-picker.js";
import {
  InteractiveConversationProvider,
  InteractiveWorkbenchPage,
  InteractiveWorkbenchSidebar,
} from "../src/modules/conversation/interactive-workbench.js";
import {
  type InteractiveEvent,
  type InteractiveSession,
  type InteractiveSessionCommand,
  interactiveConversationRuntime,
} from "../src/platform/interactive-conversation-runtime.js";
import { workbenchBranchBookmarks } from "../src/platform/workbench-presentation-storage.js";

const id = (n: number) => n.toString(16).padStart(32, "0");
const point = { turn_id: id(101), turn_epoch: id(102), final_item_id: id(103) };
const workspace = "workspace",
  person = "a".repeat(64);
function session(n: number, title: string): InteractiveSession {
  return {
    project_id: id(1),
    logical_project: false,
    owner_epoch: 1,
    permission_mode: "user_approval",
    can_branch: true,
    session: {
      authority: "workbench",
      source_workspace_id: workspace,
      conversation_id: id(n),
    },
    target: { kind: "workbench" },
    title,
    state: "open",
    revision: 1,
    created_at_unix_ms: n,
    updated_at_unix_ms: n,
    capabilities: { send: true, rename: true, close: true },
  };
}
const source = session(11, "原来的问题"),
  child = session(12, "另一种解法"),
  sister = session(13, "另一种解法"),
  other = session(14, "下一轮");
const ref = (s: InteractiveSession) => ({
  project_id: s.project_id,
  conversation_id: s.session.conversation_id,
  owner_epoch: s.owner_epoch,
});
const edge = (c: InteractiveSession, p = point) => ({
  source: ref(source),
  point: p,
  child: ref(c),
});

test("branch choices require the visible workspace, epoch and exact answer, not matching titles", () => {
  const links = [
    edge(child),
    edge(sister),
    edge(other, { ...point, turn_epoch: id(110) }),
  ];
  const all = [source, child, sister, other];
  assert.deepEqual(
    branchNavigation(source, all, links, false)
      .fromAnswer(point)
      .options.map((x) => x.session),
    [child, sister],
  );
  assert.equal(
    branchNavigation(
      source,
      [source, { ...child, title: "新的标题" }],
      links,
      false,
    ).fromAnswer(point).options[0]?.session.title,
    "新的标题",
  );
  assert.deepEqual(
    branchNavigation(child, all, links, false).related.options.map(
      (x) => x.session,
    ),
    [source, sister],
  );
  assert.deepEqual(
    branchNavigation(child, [child, sister], links, false).related.options,
    [],
    "hidden parent does not expose siblings",
  );
  const scopeChanged = { ...child, owner_epoch: 2 };
  assert.deepEqual(
    branchNavigation(
      scopeChanged,
      [scopeChanged, ...all.slice(2)],
      links,
      false,
    ).related.options,
    [],
  );
  const foreign = {
    ...child,
    session: { ...child.session, source_workspace_id: "other" },
  };
  assert.deepEqual(
    branchNavigation(source, [source, foreign], links, false).related.options,
    [],
  );
  assert.equal(
    branchNavigation(source, [source], links, true).fromAnswer(point).more,
    true,
  );
  assert.deepEqual(branchNavigation(child, [source], links, true).related, {
    options: [],
    more: true,
  });
  assert.equal(
    branchNavigation(source, [source], links, false).fromAnswer(point).more,
    false,
  );
  const { can_branch: _unused, ...readOnly } = source;
  assert.deepEqual(
    branchNavigation(readOnly, all, links, false).related.options,
    [],
  );
});

for (const confirmation of ["direct", "receipt"] as const)
  test(`production branch pickers and cold reopen are read-only after ${confirmation} confirmation`, async () => {
    const { JSDOM } = createRequire(import.meta.url)("jsdom");
    const dom = new JSDOM("<!doctype html><div id='root'></div>", {
      url: "https://fixture.invalid/",
      pretendToBeVisual: true,
    });
    const doc = dom.window.document as Document;
    const globals = {
      window: dom.window,
      document: doc,
      localStorage: dom.window.localStorage,
      IS_REACT_ACT_ENVIRONMENT: true,
    };
    const previous = Object.keys(globals).map(
      (name) =>
        [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
    );
    for (const [name, value] of Object.entries(globals))
      Object.defineProperty(globalThis, name, {
        configurable: true,
        writable: true,
        value,
      });
    const { createRoot } = await import("react-dom/client");
    const root = doc.getElementById("root")!;
    let ui = createRoot(root),
      created = false,
      turns = 0,
      childNoLongerReadable = false;
    const writes: InteractiveSessionCommand[] = [];
    const terminal = { ...point, state: "completed" as const, code: null, working_ms: 20 };
    const events: InteractiveEvent[] = [
      {
        kind: "item.completed",
        sequence: 1,
        eventId: id(201),
        payload: {
          turn_id: point.turn_id,
          turn_epoch: point.turn_epoch,
          item_id: id(210),
          item_type: "user_message",
          text: "question",
        },
      },
      {
        kind: "item.completed",
        sequence: 2,
        eventId: id(202),
        payload: {
          turn_id: point.turn_id,
          turn_epoch: point.turn_epoch,
          item_id: point.final_item_id,
          item_type: "assistant_message",
          text: "confirmed answer",
        },
      },
      {
        kind: "turn.state",
        sequence: 3,
        eventId: id(203),
        payload: terminal,
      },
    ];
    const runtime: typeof interactiveConversationRuntime = {
      ...interactiveConversationRuntime,
      listProjects: async () => ({
        projects: [
          {
            project_id: source.project_id,
            title: "项目",
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            has_directory: false,
            parent_project_id: null,
            capabilities: {
              create_project: true,
              create_session: true,
              rename: true,
              delete: true,
            },
          },
        ],
        nextCursor: null,
      }),
      listSessions: async (_cursor, project) => ({
        sessions:
          created && !(childNoLongerReadable && project === source.project_id)
            ? [source, child]
            : [source],
        nextCursor: null,
      }),
      modelOptions: async () => ({
        options: [],
        default_model_option_ref: null,
        settings_revision: 1,
        catalog_revision: 1,
      }),
      readAgents: async () => ({
        self: {
          agent_uid: id(75),
          role: "general",
          state: "idle",
          turn_id: null,
        },
        children: [],
        peers: [],
        managerUid: null,
        remaining: 0,
        nextCursor: null,
      }),
      readEvents: async () => assert.fail("branch navigation must use the history window"),
      readHistory: async (s, ownerEpoch, request) => {
        const original = s.conversation_id === source.session.conversation_id;
        assert.equal(ownerEpoch, original ? source.owner_epoch : child.owner_epoch);
        const startSequence = request.mode === "follow" ? request.sequence : 0;
        const rows = original ? events.slice(startSequence) : [];
        return {
          startSequence,
          page: {
            events: rows,
            nextSequence: startSequence + rows.length,
            hasMore: false,
            tailIncomplete: false,
            retryAfterMs: null,
          },
          ...(request.mode === "preview" ? {} : {
            state: { activeTurns: [], approvals: [], compacting: false, receipts: new Map(),
              ...(original ? { terminal } : {}) },
          }),
        };
      },
      mutateSession: async (command) => {
        writes.push(command);
        assert.equal(command.action, "branch");
        created = true;
        if (confirmation === "receipt") throw new Error("Lost branch response");
        return child;
      },
      readDirectoryReceipt: async () => ({
        status: "committed",
        project_id: child.project_id,
        conversation_id: child.session.conversation_id,
      }),
      turn: async () => {
        turns++;
        throw new Error("Switching views must not send");
      },
    };
    const render = () =>
      act(async () =>
        ui.render(
          <InteractiveConversationProvider
            active
            workspaceId={workspace}
            presentationOwnerId={person}
            runtime={runtime}
            scheduleRuntime={undefined}
          >
            <InteractiveWorkbenchSidebar />
            <InteractiveWorkbenchPage localAvailable />
          </InteractiveConversationProvider>,
        ),
      );
    const button = (name: string) => {
      const el = [...doc.querySelectorAll("button")].find(
        (x) =>
          (x.getAttribute("aria-label") ?? x.textContent?.trim()) === name &&
          !x.closest("[hidden]"),
      );
      assert.ok(el, name);
      return el;
    };
    const choose = (label: string, item: InteractiveSession) =>
      act(async () => {
        const select = doc.querySelector<HTMLSelectElement>(
          `select[aria-label="${label}"]`,
        );
        assert.ok(select, label);
        select.value = branchSessionKey(item);
        assert.notEqual(select.value, "");
        select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
      });
    try {
      await render();
      await act(async () => button(source.title).click());
      assert.equal(
        doc.querySelector('select[aria-label="切换会话分支"]'),
        null,
      );
      await act(async () => button("从这里创建分支").click());
      if (confirmation === "receipt") {
        assert.deepEqual(
          workbenchBranchBookmarks(person, workspace).snapshot(),
          [],
        );
        await act(async () => button("核对原操作").click());
      }
      await choose("切换会话分支", source);
      assert.equal(button(source.title).getAttribute("aria-current"), "page");
      await choose("选择这条回答的分支", child);
      assert.equal(button(child.title).getAttribute("aria-current"), "page");
      assert.equal(writes.length, 1);
      assert.equal(turns, 0);
      assert.deepEqual(workbenchBranchBookmarks(person, workspace).snapshot(), [
        edge(child),
      ]);
      assert.deepEqual(
        workbenchBranchBookmarks("b".repeat(64), workspace).snapshot(),
        [],
      );
      assert.deepEqual(
        workbenchBranchBookmarks(person, "other").snapshot(),
        [],
      );
      await act(async () => ui.unmount());
      ui = createRoot(root);
      await render();
      await act(async () => button(child.title).click());
      await choose("切换会话分支", source);
      assert.equal(button(source.title).getAttribute("aria-current"), "page");
      childNoLongerReadable = true;
      await choose("选择这条回答的分支", child);
      assert.equal(button(source.title).getAttribute("aria-current"), "page");
      assert.ok(
        doc.body.textContent?.includes("暂时无法核对这个分支，未切换会话。"),
      );
      assert.equal(writes.length, 1);
      assert.equal(turns, 0);
    } finally {
      await act(async () => ui.unmount());
      dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    }
  });
