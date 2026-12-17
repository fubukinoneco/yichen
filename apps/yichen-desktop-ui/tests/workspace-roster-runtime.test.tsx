import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { WorkspaceMemberList } from "../src/components/server/workspace-member-list.js";
import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { createPersonalConversationRuntime } from "../src/platform/personal-conversation-runtime.js";
import {
  createWorkspaceRosterRuntime,
  parsePersonalRoster,
  parseServerRoster,
  personalRosterRows,
  rosterConnectionState,
  serverRosterRows,
} from "../src/platform/workspace-roster-runtime.js";
import type { WorkspaceInterconnectSnapshot } from "../src/platform/workspace-interconnect-runtime.js";

const workspace = "1".repeat(32);
const person = "a".repeat(64);
const host = {
  person_id: person,
  device_id: "b".repeat(32),
  source_workspace_id: workspace,
};
const source = {
  kind: "personal" as const,
  workspaceId: workspace,
  localHost: true,
};
const connection = {
  connection_state: "connected" as const,
  last_authenticated_contact_at_unix_ms: 10,
  connected_until_unix_ms: 1_200_010,
  source_now_unix_ms: 10,
};
function personalPage() {
  return parsePersonalRoster(
    {
      version: 1,
      host_source_ref: host,
      audience: "owner_history",
      history_coverage: "unknown",
      source_now_unix_ms: 10,
      entries: [
        {
          source_ref: host,
          device_name: "Synthetic desktop",
          workspace_display_name: null,
          is_current_host: true,
          authorization: "authorized",
          connection,
          beichen: {
            actor_id: "c".repeat(32),
            display_name: "Synthetic Beichen",
            profile_revision: "1",
            accepting: true,
          },
        },
      ],
    },
    workspace,
  );
}
function serverPage() {
  return parseServerRoster(
    {
      version: 1,
      server_id: "2".repeat(32),
      workspace_id: workspace,
      audience: "owner_history",
      source_now_unix_ms: 10,
      next_after_actor_id: null,
      entries: [
        {
          actor_id: "3".repeat(32),
          display_name: "Synthetic user",
          is_self: true,
          connection,
          source: {
            kind: "member",
            member_id: "3".repeat(32),
            status: "active",
          },
        },
        {
          actor_id: "4".repeat(32),
          display_name: "Synthetic user AI",
          is_self: false,
          connection,
          source: {
            kind: "guest_ai",
            owner_member_id: "3".repeat(32),
            source_workspace_id: workspace,
            enabled: true,
          },
        },
        {
          actor_id: "5".repeat(32),
          display_name: "Native AI",
          is_self: false,
          connection: null,
          source: {
            kind: "native_software",
            source_ref: { ...host, software_id: "beichen" },
            accepting: true,
            profile_revision: "1",
          },
        },
        {
          actor_id: "6".repeat(32),
          display_name: "Host AI",
          is_self: false,
          connection: null,
          source: {
            kind: "host_framework",
            enabled: true,
            profile_revision: "1",
          },
        },
      ],
    },
    workspace,
  );
}
const unusedServer = async () => {
  throw new Error("unexpected server reader");
};
const flushPoll = () => new Promise<void>((resolve) => setImmediate(resolve));

function personalContext(bindingFence: string) {
  return {
    workspace_id: workspace,
    binding_fence: bindingFence,
    can_manage_groups: true,
    native_author: {
      actor_id: person,
      actor_kind: "human",
      display_name: "Synthetic user",
      source_device_id: host.device_id,
      source_workspace_id: workspace,
      avatar_data_url: null,
    },
  };
}

test("personal roster rejects cross-person, duplicate sources and false host attribution", () => {
  const page = personalPage();
  assert.throws(() =>
    parsePersonalRoster(
      {
        ...page,
        entries: [
          {
            ...page.entries[0],
            source_ref: { ...host, person_id: "f".repeat(64) },
          },
        ],
      },
      workspace,
    ),
  );
  assert.throws(() =>
    parsePersonalRoster(
      { ...page, entries: [...page.entries, ...page.entries] },
      workspace,
    ),
  );
  assert.throws(() =>
    parsePersonalRoster(
      { ...page, entries: [{ ...page.entries[0], is_current_host: false }] },
      workspace,
    ),
  );
  assert.throws(() => parsePersonalRoster(page, "9".repeat(32)));
});

test("connected personal devices with the same assistant name retain separate receive states", () => {
  const page = personalPage();
  const peer = {
    ...page.entries[0],
    source_ref: { ...host, device_id: "e".repeat(32), source_workspace_id: "peer" },
    device_name: "Phone",
    is_current_host: false,
    beichen: { ...page.entries[0]?.beichen, actor_id: "d".repeat(32), accepting: false },
  };
  const rows = personalRosterRows(
    parsePersonalRoster({ ...page, entries: [...page.entries, peer] }, workspace),
    () => "connected",
  );
  assert.equal(rows[0]?.personalActor?.accepting, true);
  assert.equal(rows[1]?.state, "connected");
  assert.deepEqual(rows[1]?.personalActor, {
    actor_id: peer.beichen.actor_id,
    source_device_id: peer.source_ref.device_id,
    source_workspace_id: peer.source_ref.source_workspace_id,
    accepting: false,
  });
});

test("personal current projection cannot show revoked history or fabricate its connection", () => {
  const page = personalPage();
  const entry = {
    ...page.entries[0],
    authorization: "revoked",
    connection: null,
  };
  assert.throws(() =>
    parsePersonalRoster(
      { ...page, audience: "current_projection", entries: [entry] },
      workspace,
    ),
  );
  assert.throws(() =>
    parsePersonalRoster(
      { ...page, entries: [{ ...entry, connection }] },
      workspace,
    ),
  );
  const accepted = parsePersonalRoster(
    { ...page, entries: [entry] },
    workspace,
  );
  const revoked = personalRosterRows(accepted, () => {
    throw new Error("revoked source must not read presence");
  })[0];
  assert.equal(revoked?.state, "revoked");
  assert.equal(revoked?.personalActor, undefined);
});

test("source-clock observations preserve the 20-minute equality and reject malformed clocks", () => {
  const page = personalPage();
  const parse = (value: unknown) =>
    parsePersonalRoster(
      { ...page, entries: [{ ...page.entries[0], connection: value }] },
      workspace,
    );
  parse({ ...connection, source_now_unix_ms: 1_200_010 });
  parse({
    ...connection,
    source_now_unix_ms: 1_200_011,
    connection_state: "disconnected",
  });
  assert.throws(() => parse({ ...connection, source_now_unix_ms: 1_200_011 }));
  assert.throws(() =>
    parse({ ...connection, connected_until_unix_ms: 1_200_011 }),
  );
  assert.throws(() => parse({ ...connection, source_now_unix_ms: 9 }));
});

test("roster display names preserve the native Unicode character bound", () => {
  const page = personalPage();
  const parse = (name: string) =>
    parsePersonalRoster(
      { ...page, entries: [{ ...page.entries[0], device_name: name }] },
      workspace,
    );
  assert.equal(
    parse("\u{1F600}".repeat(128)).entries[0]?.device_name?.length,
    256,
  );
  assert.throws(() => parse("\u{1F600}".repeat(129)));
  assert.throws(() => parse("device\nname"));
  assert.throws(() => parse("   "));
});

test("personal roster uses one cold context then one bounded readonly action per refresh", async () => {
  const actions: string[] = [];
  const fence = "f".repeat(64);
  const runtime = createPersonalConversationRuntime(
    async <TRequest, TResponse>(
      _command: string,
      _protocol: string,
      request: TRequest,
    ) => {
      const value = request as {
        action: string;
        effect: string;
        arguments: Record<string, unknown>;
      };
      actions.push(value.action);
      assert.equal(value.effect, "read_only");
      if (value.action !== "personal.context")
        assert.deepEqual(value.arguments, { expected_binding: fence });
      return {
        content_id: "conversation.personal",
        action: value.action,
        data:
          value.action === "personal.context"
            ? personalContext(fence)
            : personalPage(),
      } as TResponse;
    },
  );
  await runtime.roster!(workspace);
  await runtime.roster!(workspace);
  assert.deepEqual(actions, [
    "personal.context",
    "personal.roster",
    "personal.roster",
  ]);
});

test("same authenticated-contact observation cannot renew the monotonic display deadline", () => {
  const deadlines = new Map();
  assert.equal(
    rosterConnectionState(connection, "a", deadlines, 100, 100),
    "connected",
  );
  assert.equal(
    rosterConnectionState(connection, "a", deadlines, 1_200_000, 1_200_100),
    "connected",
  );
  assert.equal(
    rosterConnectionState(connection, "a", deadlines, 1_200_101, 1_200_101),
    "disconnected",
  );
  const next = {
    ...connection,
    last_authenticated_contact_at_unix_ms: 20,
    connected_until_unix_ms: 1_200_020,
    source_now_unix_ms: 20,
  };
  assert.equal(
    rosterConnectionState(next, "a", deadlines, 1_200_101, 1_200_101),
    "connected",
  );
  assert.equal(
    rosterConnectionState(null, "other", deadlines, 1, 1),
    "unknown",
  );
});

test("server roster pairs guest AI only with its actual member and leaves unknown software offline", () => {
  const rows = serverRosterRows([serverPage()], (_key, value) =>
    value === null ? "unknown" : "connected",
  );
  assert.equal(rows.length, 3);
  assert.deepEqual(rows[0]?.assistants, [
    { name: "Synthetic user AI", accepting: true },
  ]);
  assert.equal(rows[1]?.state, "unknown");
  assert.equal(rows[2]?.state, "unknown");
  assert.equal(rows[1]?.software, true);
});

test("server roster rejects changed member identity, forbidden current rows and invalid pagination", () => {
  const page = serverPage();
  assert.throws(() =>
    parseServerRoster(
      { ...page, entries: [{ ...page.entries[0], actor_id: "7".repeat(32) }] },
      workspace,
    ),
  );
  assert.throws(() =>
    parseServerRoster(
      {
        ...page,
        entries: [
          {
            ...page.entries[0],
            source: {
              kind: "member",
              member_id: "3".repeat(32),
              status: "removed",
            },
          },
        ],
        audience: "current_projection",
      },
      workspace,
    ),
  );
  assert.throws(() =>
    parseServerRoster(
      { ...page, entries: [{ ...page.entries[2], is_self: true }] },
      workspace,
    ),
  );
  assert.throws(() =>
    parseServerRoster(
      { ...page, next_after_actor_id: "9".repeat(32) },
      workspace,
    ),
  );
});

test("three subscribed views and simultaneous refresh share exactly one native read", async () => {
  let calls = 0;
  let resolve!: (value: ReturnType<typeof personalPage>) => void;
  const runtime = createWorkspaceRosterRuntime({
    personal: () => {
      calls += 1;
      return new Promise((done) => {
        resolve = done;
      });
    },
    server: unusedServer,
  });
  const stops = [
    runtime.subscribe(source, () => {}),
    runtime.subscribe({ ...source }, () => {}),
    runtime.subscribe(source, () => {}),
  ];
  const first = runtime.refresh(source);
  assert.equal(runtime.refresh(source), first);
  await Promise.resolve();
  assert.equal(calls, 1);
  resolve(personalPage());
  await first;
  assert.equal(runtime.snapshot(source).rows.length, 1);
  for (const stop of stops) stop();
  assert.equal(calls, 1);
});

test("local roster parks only automatic reads when personal trust is absent and resynchronizes after enabling or reconnecting", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  for (const wake of ["enable", "reconnect"] as const) {
    const actions: string[] = [];
    let hosting = false;
    const snapshot = (): WorkspaceInterconnectSnapshot => ({
      schema_version: 1,
      workspaces: { schema_version: 1, entries: [{
        workspace_id: workspace, display_name: "Synthetic desktop", kind: "local_personal", is_current: true,
        connection_state: "connected",
      }] },
      personal_hosting: {
        supported: true, enabled: hosting, beichen_enabled: true, join_password_configured: false,
        listener_state: hosting ? "listening" : "stopped", listen_addresses: [],
      },
      hosting_mode: hosting ? "both" : "server",
    });
    const bundle = createAuthenticatedServerRuntimeBundle(wake, async <TRequest, TResponse>(
      _command: string, protocol: string, payload: TRequest,
    ) => {
      if (protocol === "workspace.interconnect.snapshot") return snapshot() as TResponse;
      if (protocol === "workspace.interconnect.personal_hosting_set" || protocol === "workspace.interconnect.reconnect") {
        hosting = true;
        return snapshot() as TResponse;
      }
      assert.equal(protocol, "conversation.personal.invoke");
      const { action } = payload as { action: string };
      actions.push(action);
      if (action === "personal.context") {
        return { content_id: "conversation.personal", action, data: personalContext("f".repeat(64)) } as TResponse;
      }
      assert.equal(action, "personal.roster");
      if (!hosting) throw new DesktopRuntimeError("personal.hosting_required", "fixture");
      return { content_id: "conversation.personal", action, data: personalPage() } as TResponse;
    });
    const stop = bundle.roster.subscribe(source, () => {});
    try {
      await flushPoll();
      assert.deepEqual(actions, ["personal.context", "personal.roster"]);
      assert.equal(bundle.roster.snapshot(source).error, "成员名单暂不可用");
      await bundle.workspaceInterconnect.snapshot();
      context.mock.timers.tick(40_000);
      await flushPoll();
      assert.equal(actions.length, 2);

      await bundle.roster.refresh(source);
      assert.equal(actions.length, 3, "a manual refresh still reaches the native reader");
      if (wake === "enable") await bundle.personalDeviceControl.setHosting(true);
      else await bundle.workspaceInterconnect.reconnect("2".repeat(32));
      await flushPoll();
      assert.equal(actions.length, 4, "host changes resume a paused read immediately");
      assert.equal(bundle.roster.snapshot(source).error, null);
      assert.equal(bundle.roster.snapshot(source).rows[0]?.assistants[0]?.name, "Synthetic Beichen");
      context.mock.timers.tick(8_000);
      await flushPoll();
      assert.equal(actions.length, 5);
    } finally {
      stop();
    }
  }
});

test("local roster parks neither a real native error nor the same error on a remote projection", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  for (const localHost of [true, false]) {
    let calls = 0;
    const roster = createWorkspaceRosterRuntime({
      personal: async () => {
        calls += 1;
        if (calls === 1) throw new DesktopRuntimeError(
          localHost ? "personal.trust_operation_busy" : "personal.hosting_required", "fixture",
        );
        return localHost ? personalPage() : { ...personalPage(), audience: "current_projection" };
      },
      server: unusedServer,
    });
    const selected = { ...source, localHost };
    const stop = roster.subscribe(selected, () => {});
    try {
      await flushPoll();
      assert.equal(roster.snapshot(selected).error, "成员名单暂不可用");
      context.mock.timers.tick(8_000);
      await flushPoll();
      assert.equal(calls, 2);
      assert.equal(roster.snapshot(selected).error, null);
      assert.equal(roster.snapshot(selected).rows.length, 1);
    } finally {
      stop();
    }
  }
});

test("a host-ready observation during an older failed read cannot leave the roster parked", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  let hostReady: (() => void) | undefined;
  let rejectFirst!: (cause: unknown) => void;
  let calls = 0;
  const roster = createWorkspaceRosterRuntime({
    personal: () => {
      calls += 1;
      return calls === 1
        ? new Promise((_resolve, reject) => { rejectFirst = reject; })
        : Promise.resolve(personalPage());
    },
    subscribeLocalPersonalHosting(_workspaceId, listener) {
      hostReady = listener;
      return () => { hostReady = undefined; };
    },
    server: unusedServer,
  });
  const stop = roster.subscribe(source, () => {});
  try {
    await flushPoll();
    hostReady?.();
    rejectFirst(new DesktopRuntimeError("personal.hosting_required", "fixture"));
    await flushPoll();
    context.mock.timers.tick(8_000);
    await flushPoll();
    assert.equal(calls, 2);
    assert.equal(roster.snapshot(source).error, null);
  } finally {
    stop();
  }
});

test("late source read after the last view closes is not published", async () => {
  let resolve!: (value: ReturnType<typeof personalPage>) => void;
  const runtime = createWorkspaceRosterRuntime({
    personal: () =>
      new Promise((done) => {
        resolve = done;
      }),
    server: unusedServer,
  });
  const stop = runtime.subscribe(source, () => {});
  const pending = runtime.refresh(source);
  stop();
  resolve(personalPage());
  await pending;
  assert.deepEqual(runtime.snapshot(source).rows, []);
});

test("a remote reader cannot publish owner history even through a native-looking response", async () => {
  const runtime = createWorkspaceRosterRuntime({
    personal: async () => personalPage(),
    server: unusedServer,
  });
  const remote = { ...source, localHost: false };
  await runtime.refresh(remote);
  assert.equal(runtime.snapshot(remote).error, "成员名单暂不可用");
  assert.deepEqual(runtime.snapshot(remote).rows, []);
});

test("server pages read each cursor once and never publish a mixed server result", async () => {
  const page = serverPage();
  const calls: (string | null)[] = [];
  const runtime = createWorkspaceRosterRuntime({
    personal: async () => personalPage(),
    server: async (_workspace, _local, after) => {
      calls.push(after);
      return after === null
        ? {
            ...page,
            entries: page.entries.slice(0, 2),
            next_after_actor_id: "4".repeat(32),
          }
        : {
            ...page,
            server_id: "f".repeat(32),
            entries: page.entries.slice(2),
            next_after_actor_id: null,
          };
    },
  });
  const serverSource = { ...source, kind: "server" as const };
  await runtime.refresh(serverSource);
  assert.deepEqual(calls, [null, "4".repeat(32)]);
  assert.deepEqual(runtime.snapshot(serverSource).rows, []);
  assert.notEqual(runtime.snapshot(serverSource).error, null);
});

test("all roster views use shared row semantics without duplicate software names", async () => {
  const runtime = createWorkspaceRosterRuntime({
    personal: async () => personalPage(),
    server: async () => serverPage(),
  });
  await runtime.refresh(source);
  const personal = renderToStaticMarkup(
    <WorkspaceMemberList runtime={runtime} source={source} />,
  );
  assert.match(personal, /Synthetic desktop/u);
  assert.match(personal, /Synthetic Beichen/u);
  assert.match(personal, /data-state="connected"/u);
  const serverSource = { ...source, kind: "server" as const };
  await runtime.refresh(serverSource);
  const server = renderToStaticMarkup(
    <WorkspaceMemberList runtime={runtime} source={serverSource} />,
  );
  assert.equal(server.match(/>Native AI<\/strong>/gu)?.length, 1);
  assert.match(server, /data-state="unknown"/u);
});
