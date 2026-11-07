import assert from "node:assert/strict";
import test from "node:test";
import type {
  ServerAuthorizationGroup,
  ServerAuthorizationManagementRequest,
  ServerAuthorizationManagementSnapshot,
  ServerAuthorizationSnapshot,
  ServerRegistrationPolicy,
} from "../../../.tmp/yichen-contracts/index.js";
import { synchronizeSavedDraft } from "../src/components/server/server-authorization-panel.js";
import { mergeServerHealthSnapshot } from "../src/components/server/server-control-view.js";
import {
  createRegistrationDraft,
  reconcileRegistrationDraft,
  registrationDraftDrifted,
  synchronizeSavedRegistrationDraft,
} from "../src/components/server/server-registration-draft.js";
import type { ServerControlSnapshot } from "../src/platform/server-control-runtime.js";

const policy = (revision = 3): ServerRegistrationPolicy => ({
  schema_version: 1,
  workspace_id: "workspace-a",
  revision,
  password_required: true,
  fields: [{
    field_id: "user_nickname",
    title: "Nickname",
    description: "Public name",
    required: true,
    input_kind: "short_text",
    sort_order: 10,
  }],
});

test("password and equivalent recovery snapshots preserve unsaved registration fields", () => {
  const original = createRegistrationDraft(policy());
  const dirty = {
    ...original,
    passwordRequired: false,
    fields: original.fields.map((field) => ({ ...field, title: "Unsaved nickname" })),
  };
  const equivalent = structuredClone(policy());
  assert.notEqual(equivalent.fields, original.baseline?.fields);
  assert.equal(reconcileRegistrationDraft(dirty, equivalent), dirty);
  assert.equal(registrationDraftDrifted(dirty, equivalent), false);
});

test("real registration changes preserve dirty drafts but refresh clean drafts and new workspaces", () => {
  const original = createRegistrationDraft(policy());
  const dirty = { ...original, passwordRequired: false };
  const external = { ...policy(4), password_required: false };
  assert.equal(reconcileRegistrationDraft(dirty, external), dirty);
  assert.equal(registrationDraftDrifted(dirty, external), true);
  assert.equal(reconcileRegistrationDraft(original, external).baseline, external);
  const other = { ...policy(1), workspace_id: "workspace-b" };
  const changed = reconcileRegistrationDraft(dirty, other);
  assert.equal(changed.baseline, other);
  assert.equal(changed.passwordRequired, true);
});

test("registration save advances only its baseline without erasing newer field or mode input", () => {
  const submitted = createRegistrationDraft(policy());
  const fields = submitted.fields.map((field) => ({ ...field, title: "Typed during request" }));
  const current = { ...submitted, fields, passwordRequired: false };
  const saved = policy(4);
  const next = synchronizeSavedRegistrationDraft(current, submitted, saved);
  assert.equal(next.baseline, saved);
  assert.equal(next.fields, fields);
  assert.equal(next.passwordRequired, false);
  assert.equal(registrationDraftDrifted(next, saved), false);
  const rebased = { ...current, baseline: policy(5) };
  assert.equal(synchronizeSavedRegistrationDraft(rebased, submitted, saved), rebased);
  const otherSource = createRegistrationDraft({ ...policy(1), workspace_id: "workspace-b" });
  assert.equal(synchronizeSavedRegistrationDraft(otherSource, submitted, saved), otherSource);
});

const serverSnapshot = (registration_policy: ServerRegistrationPolicy): ServerControlSnapshot => ({
  schema_version: 1,
  initialized: true,
  server_supported: true,
  server_id: "server-a",
  workspace_id: registration_policy.workspace_id,
  registration_policy,
  join_password_configured: true,
  policy_generation: 1,
  roles: [],
  listener: {
    desired_enabled: false,
    enabled: false,
    state: "stopped",
    recovery_state: "not_requested",
    listen_addresses: [],
    tls_fingerprint: null,
    error_code: null,
    connection_capacity: 32,
    active_connections: 0,
    rejected_connections: 0,
    worker_spawn_failures: 0,
  },
  pending_applications: [],
  members: [],
  content: [],
  stale: false,
  refreshed_at_unix_ms: 0,
});

test("late same-source policy snapshots cannot rewind revision or replace other-domain evidence", () => {
  const latest = serverSnapshot(policy(5));
  const late = {
    ...serverSnapshot(policy(4)),
    stale: true,
    stale_reason_code: "server.database_unavailable",
  };
  const result = mergeServerHealthSnapshot({ phase: "ready", value: latest }, late);
  assert.equal(result.registration_policy, latest.registration_policy);
  assert.equal(result.listener, late.listener);
  assert.equal(result.stale, true);
  assert.equal(result.stale_reason_code, late.stale_reason_code);
  const other = serverSnapshot({ ...policy(1), workspace_id: "workspace-b" });
  assert.equal(mergeServerHealthSnapshot({ phase: "ready", value: latest }, other), other);
  assert.equal(mergeServerHealthSnapshot({ phase: "loading" }, late), late);
});

const authorization = (permissionId?: string): ServerAuthorizationSnapshot => ({
  schema_version: 1,
  grants: permissionId === undefined ? [] : [{ permission_id: permissionId, definition_version: 1, security_epoch: 1 }],
  file_rules: [],
});
const group = (revision = 1): ServerAuthorizationGroup => ({
  group_id: "member",
  display_name: "Members",
  revision,
  template_revision: revision,
  template: authorization(),
});
type Draft = NonNullable<Parameters<typeof synchronizeSavedDraft>[0]>;
const draft = (): Draft => ({
  selection: {},
  kind: "group",
  id: "member",
  revision: 1,
  templateRevision: 1,
  name: "Unsaved group name",
  snapshot: authorization("module:server.forum:manage"),
});
const snapshot = (value: ServerAuthorizationGroup): ServerAuthorizationManagementSnapshot => ({
  schema_version: 1,
  workspace_id: "workspace-a",
  local_owner: true,
  initialized: true,
  active: true,
  groups: [value],
  members: [],
  permissions: [],
});
const write = (
  mutation: Extract<ServerAuthorizationManagementRequest, { kind: "write" }>["request"]["mutation"],
): ServerAuthorizationManagementRequest => ({
  kind: "write",
  request: { operation_id: "operation", trace_id: "trace", mutation },
});

test("template saves preserve group-name input and use the receipt baseline, not a later snapshot", () => {
  const submitted = draft();
  const request = write({
    kind: "save_template", group_id: submitted.id,
    expected_revision: submitted.revision, expected_template_revision: submitted.templateRevision,
    template: submitted.snapshot,
  });
  const saved = { ...group(2), template: submitted.snapshot };
  const receipt = { operation_id: "operation", changed: true, members: [], group: saved };
  const next = synchronizeSavedDraft(submitted, request, snapshot(group(9)), receipt, submitted);
  assert.equal(next?.name, submitted.name);
  assert.equal(next?.revision, 2);
  assert.equal(next?.templateRevision, 2);
  assert.deepEqual(next?.snapshot, submitted.snapshot);
  const laterInput = { ...submitted, snapshot: authorization("module:system.resource_manager:manage") };
  assert.equal(synchronizeSavedDraft(laterInput, request, snapshot(saved), receipt, submitted)?.snapshot, laterInput.snapshot);
});

test("rename saves never erase permission drafts and retain names entered after submission", () => {
  const submitted = draft();
  const request = write({ kind: "rename_group", group_id: submitted.id, expected_revision: 1, display_name: submitted.name });
  const saved = { ...group(2), display_name: submitted.name, template_revision: 1 };
  const receipt = { operation_id: "operation", changed: true, members: [], group: saved };
  const next = synchronizeSavedDraft(submitted, request, snapshot(saved), receipt, submitted);
  assert.equal(next?.snapshot, submitted.snapshot);
  assert.equal(next?.templateRevision, 1);
  const laterInput = { ...submitted, name: "Typed after submit" };
  assert.equal(synchronizeSavedDraft(laterInput, request, snapshot(saved), receipt, submitted)?.name, laterInput.name);
});

test("a late group save cannot touch another selection, including the same id selected again", () => {
  const submitted = draft();
  const request = write({ kind: "rename_group", group_id: submitted.id, expected_revision: 1, display_name: submitted.name });
  const receipt = { operation_id: "operation", changed: true, members: [], group: group(2) };
  for (const selected of [draft(), { ...draft(), id: "administrator" }])
    assert.equal(synchronizeSavedDraft(selected, request, snapshot(group(2)), receipt, submitted), selected);
  const newerBaseline = { ...submitted, revision: 4 };
  assert.equal(synchronizeSavedDraft(newerBaseline, request, snapshot(group(4)), receipt, submitted), newerBaseline);
  assert.equal(synchronizeSavedDraft(submitted, request, snapshot(group(2)), { ...receipt, group: null }, submitted), submitted);
});
