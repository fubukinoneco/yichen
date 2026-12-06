import assert from "node:assert/strict";
import test from "node:test";

test("dialogue memory is a read-only paged dataset, not a mutation or detail dataset", () => {
  const base = {
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-dialogue-page",
    action: "business_query",
    payload: {
      dataset: "formal_memory_dialogue",
      query_text: null,
      limit: 20,
      offset: 20,
      max_output_bytes: 40_960,
    },
  };
  assert.equal(decodeXingshiFormalBridgeRequest(base).status, "accepted");
  const detail = {
    ...base,
    action: "business_get",
    payload: {
      dataset: "formal_memory",
      record_id: "memory-1",
      modified_at: "2026-08-30T12:00:00.000+08:00",
      byte_offset: 0,
      max_output_bytes: 32_768,
    },
  };
  assert.equal(decodeXingshiFormalBridgeRequest(detail).status, "accepted");
  assert.equal(
    decodeXingshiFormalBridgeRequest({
      ...detail,
      payload: {
        ...detail.payload,
        dataset: "formal_memory_dialogue",
      },
    }).status,
    "rejected",
  );
  const save = {
    ...base,
    action: "business_save",
    payload: {
      mutation_id: "mutation-1",
      password: "single-use-password",
      mutation: {
        dataset: "cognition_records",
        action: "update",
        record_id: "record-1",
        person_id: null,
        expected_modified_at: "2026-08-30T12:00:00.000+08:00",
        payload: { content: "修正内容" },
        reason: "人工校对",
        source_refs: ["20260827-010203004+0800-000000001A"],
      },
    },
  };
  assert.equal(decodeXingshiFormalBridgeRequest(save).status, "accepted");
  assert.equal(
    decodeXingshiFormalBridgeRequest({
      ...save,
      payload: {
        ...save.payload,
        mutation: {
          ...save.payload.mutation,
          dataset: "formal_memory_dialogue",
        },
      },
    }).status,
    "rejected",
  );
});

import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  createXingshiFormalRuntime,
  decodeXingshiFormalBridgeRequest,
  dispatchXingshiFormalBridgeRequest,
  isTrustedXingshiFormalBridgeEvent,
  XINGSHI_FORMAL_BRIDGE_ACTIONS,
  XINGSHI_FORMAL_BRIDGE_MAINTENANCE_MAX_MESSAGE_BYTES,
  XINGSHI_FORMAL_BRIDGE_MAX_MESSAGE_BYTES,
  XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
  XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
  XINGSHI_FORMAL_BRIDGE_VERSION,
  XINGSHI_FORMAL_COMMANDS,
  type XingshiFormalBridgeRequest,
  type XingshiFormalCommandInvoker,
  xingshiFormalBridgeOrigin,
  xingshiFormalBridgeReady,
} from "../src/platform/xingshi-formal-runtime.js";

test("formal runtime fixes all Tauri and protocol command names", async () => {
  const calls: Array<
    Readonly<{
      tauriCommand: string;
      protocolCommand: string;
      payload: unknown;
    }>
  > = [];
  const invokeCommand: XingshiFormalCommandInvoker = async <
    TRequest,
    TResponse,
  >(
    tauriCommand: string,
    protocolCommand: string,
    payload: TRequest,
  ): Promise<TResponse> => {
    calls.push({ tauriCommand, protocolCommand, payload });
    return {} as TResponse;
  };
  const runtime = createXingshiFormalRuntime(invokeCommand);

  await runtime.health();
  await runtime.graphRead();
  await runtime.settingsGet();
  await runtime.settingsUpdate({
    enabled: true,
    timezone_name: "Asia/Hong_Kong",
    expected_revision: 3,
  });
  await runtime.runOnce({
    task_kind: "weekly_journal",
    period_key: "2026-W31",
  });
  await runtime.get({ run_id: "run-1" });
  await runtime.cancel({ job_id: "job-1", expected_revision: 4 });
  await runtime.followupRetry!({ job_id: "job-1", expected_revision: 5 });
  await runtime.businessQuery({
    dataset: "formal_memory",
    query_text: null,
    limit: 50,
    offset: 0,
    max_output_bytes: 40_000,
  });
  await runtime.businessSave({
    mutation_id: "business-save-1",
    password: "single-use-password",
    mutation: {
      dataset: "cognition_records",
      action: "update",
      record_id: "cognition-1",
      person_id: null,
      expected_modified_at: "2026-08-30T12:00:00.000+08:00",
      payload: {
        content: "修正后的认知记录。",
      },
      reason: "人工校对表格内容",
      source_refs: ["20260827-010203004+0800-000000001A"],
    },
  });
  await runtime.businessGet({
    dataset: "relationship_records",
    record_id: "person-1",
    modified_at: "2026-08-30T12:00:00.000+08:00",
    byte_offset: 0,
    max_output_bytes: 32_768,
  });
  await runtime.organizerScheduleStatus();
  await runtime.manualStatus!({});
  await runtime.externalAccessStatus!();
  await runtime.memoryMaintenanceTarget({ canonical_memory_id: "memory-1" });
  await runtime.memoryMaintain({
    actor_person_id: "PID_A",
    password: "secret",
    canonical_memory_id: "memory-1",
    expected_modified_at: "2026-08-30T12:00:00.000+08:00",
    action: "tombstone",
    zones: null,
    reason: "manual correction",
  });

  assert.deepEqual(
    calls.map(({ tauriCommand, protocolCommand }) => ({
      tauriCommand,
      protocolCommand,
    })),
    Object.values(XINGSHI_FORMAL_COMMANDS),
  );
  assert.deepEqual(calls[0]?.payload, {});
  assert.deepEqual(calls[1]?.payload, {});
  assert.deepEqual(calls[2]?.payload, {});
  assert.deepEqual(calls[3]?.payload, {
    enabled: true,
    timezone_name: "Asia/Hong_Kong",
    expected_revision: 3,
  });
});

test("bridge protocol constants and allowed actions are exact", () => {
  assert.equal(
    XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    "yichen.beichen.xingshi_formal",
  );
  assert.equal(
    XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    "yichen.desktop.xingshi_formal",
  );
  assert.equal(XINGSHI_FORMAL_BRIDGE_VERSION, 1);
  assert.equal(XINGSHI_FORMAL_BRIDGE_MAX_MESSAGE_BYTES, 64 * 1024);
  assert.equal(XINGSHI_FORMAL_BRIDGE_MAINTENANCE_MAX_MESSAGE_BYTES, 384 * 1024);
  assert.deepEqual(XINGSHI_FORMAL_BRIDGE_ACTIONS, [
    "health",
    "graph_read",
    "settings_get",
    "settings_update",
    "run_once",
    "get",
    "cancel",
    "followup_retry",
    "business_query",
    "business_save",
    "business_get",
    "memory_maintenance_target",
    "memory_maintain",
    "organizer_schedule_status",
    "manual_status",
    "external_access_status",
    "migration_export", "migration_import", "migration_status", "migration_confirm", "migration_save",
    "backup_reference_open", "backup_reference", "repair_owner", "repair_proposals", "repair_confirm",
  ]);
  assert.deepEqual(xingshiFormalBridgeReady(), {
    source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    ready: true,
  });
});

test("external access status is a passive empty-payload command with no bypass field", async () => {
  const calls: Array<Readonly<{ tauriCommand: string; protocolCommand: string; payload: unknown }>> = [];
  const invoke: XingshiFormalCommandInvoker = async <TRequest, TResponse>(
    tauriCommand: string, protocolCommand: string, payload: TRequest,
  ): Promise<TResponse> => {
    calls.push({ tauriCommand, protocolCommand, payload });
    return { schema_version: 1, state: "locked", reason: "xingshi.formal.external_access_locked" } as unknown as TResponse;
  };
  const runtime = createXingshiFormalRuntime(invoke);
  const request: XingshiFormalBridgeRequest = {
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE, version: 1,
    request_id: "request-access-status", action: "external_access_status", payload: {},
  };
  assert.equal(decodeXingshiFormalBridgeRequest(request).status, "accepted");
  assert.equal(decodeXingshiFormalBridgeRequest({ ...request, payload: { bypass: true } }).status, "rejected");
  const response = await dispatchXingshiFormalBridgeRequest(request, runtime);
  assert.equal(response.ok, true);
  assert.deepEqual(calls, [{ tauriCommand: "xingshi_external_access_status",
    protocolCommand: "xingshi.formal.external_access.status", payload: {} }]);
});

test("bridge decoder accepts only exact versioned requests and payloads", () => {
  assert.equal(
    decodeXingshiFormalBridgeRequest({
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: "request-formal-graph",
      action: "graph_read",
      payload: {},
    }).status,
    "accepted",
  );
  const accepted = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-01",
    action: "settings_update",
    payload: {
      enabled: true,
      timezone_name: "Asia/Hong_Kong",
      expected_revision: 2,
    },
  });
  assert.equal(accepted.status, "accepted");

  const invalidPayload = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-02",
    action: "cancel",
    payload: {
      job_id: "job-1",
      expected_revision: 2,
      tauri_command: "arbitrary_command",
    },
  });
  assert.deepEqual(invalidPayload, {
    status: "rejected",
    requestId: "request-02",
    errorCode: "xingshi.formal.bridge.invalid_request",
  });

  const unsupported = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-03",
    action: "invoke_anything",
    payload: {},
  });
  assert.deepEqual(unsupported, {
    status: "rejected",
    requestId: "request-03",
    errorCode: "xingshi.formal.bridge.unsupported_action",
  });

  const businessQuery = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-business-query",
    action: "business_query",
    payload: {
      dataset: "formal_memory",
      query_text: null,
      limit: 50,
      offset: 0,
      max_output_bytes: 40_000,
    },
  });
  assert.equal(businessQuery.status, "accepted");
  assert.equal(
    decodeXingshiFormalBridgeRequest({
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: "request-business-query-large-offset",
      action: "business_query",
      payload: {
        dataset: "formal_memory",
        query_text: null,
        limit: 100,
        offset: 50_000,
        max_output_bytes: 40_000,
      },
    }).status,
    "accepted",
  );

  const businessGet = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-business-get",
    action: "business_get",
    payload: {
      dataset: "relationship_records",
      record_id: "person-1",
      modified_at: "2026-08-30T12:00:00.000+08:00",
      byte_offset: 0,
      max_output_bytes: 32_768,
    },
  });
  assert.equal(businessGet.status, "accepted");

  const businessSave = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-business-save",
    action: "business_save",
    payload: {
      mutation_id: "business-save-1",
      password: "single-use-password",
      mutation: {
        dataset: "cognition_records",
        action: "update",
        record_id: "cognition-1",
        person_id: null,
        expected_modified_at: "2026-08-30T12:00:00.000+08:00",
        payload: { content: "修正后的认知记录。" },
        reason: "人工校对表格内容",
        source_refs: ["20260827-010203004+0800-000000001A"],
      },
    },
  });
  assert.equal(businessSave.status, "accepted");

  const nonPageAlignedQuery = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-business-query-nonpage",
    action: "business_query",
    payload: {
      dataset: "formal_memory",
      query_text: null,
      limit: 50,
      offset: 1,
      max_output_bytes: 40_000,
    },
  });
  assert.equal(nonPageAlignedQuery.status, "rejected");

  const formalMemoryBusinessGet = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-business-get-other-dataset",
    action: "business_get",
    payload: {
      dataset: "formal_memory",
      record_id: "memory-1",
      modified_at: "2026-08-30T12:00:00.000+08:00",
      byte_offset: 0,
      max_output_bytes: 32_768,
    },
  });
  assert.equal(formalMemoryBusinessGet.status, "accepted");

  const organizerScheduleStatus = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-organizer-schedule-status",
    action: "organizer_schedule_status",
    payload: {},
  });
  assert.equal(organizerScheduleStatus.status, "accepted");

  const maintenanceTarget = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-memory-target",
    action: "memory_maintenance_target",
    payload: { canonical_memory_id: "memory-1" },
  });
  assert.equal(maintenanceTarget.status, "accepted");

  const tombstone = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-memory-tombstone",
    action: "memory_maintain",
    payload: {
      actor_person_id: "PID_A",
      password: "secret",
      canonical_memory_id: "memory-1",
      expected_modified_at: "2026-08-30T12:00:00.000+08:00",
      action: "tombstone",
      zones: null,
      reason: "manual correction",
    },
  });
  assert.equal(tombstone.status, "accepted");

  const tombstoneWithZones = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-memory-tombstone-invalid",
    action: "memory_maintain",
    payload: {
      actor_person_id: "PID_A",
      password: "secret",
      canonical_memory_id: "memory-1",
      expected_modified_at: "2026-08-30T12:00:00.000+08:00",
      action: "tombstone",
      zones: {},
      reason: "manual correction",
    },
  });
  assert.equal(tombstoneWithZones.status, "rejected");

  const largeMaintenance = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-memory-large-update",
    action: "memory_maintain",
    payload: {
      actor_person_id: "PID_A",
      password: "secret",
      canonical_memory_id: "memory-1",
      expected_modified_at: "2026-08-30T12:00:00.000+08:00",
      action: "update",
      zones: { body_parts: [{ text: "x".repeat(70_000) }] },
      reason: "manual correction",
    },
  });
  assert.equal(largeMaintenance.status, "accepted");

  const excessiveMaintenance = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-memory-excessive-update",
    action: "memory_maintain",
    payload: {
      actor_person_id: "PID_A",
      password: "secret",
      canonical_memory_id: "memory-1",
      expected_modified_at: "2026-08-30T12:00:00.000+08:00",
      action: "update",
      zones: { body_parts: [{ text: "x".repeat(400_000) }] },
      reason: "manual correction",
    },
  });
  assert.equal(excessiveMaintenance.status, "ignored");

  const organizerScheduleStatusWithExtraField =
    decodeXingshiFormalBridgeRequest({
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: "request-organizer-schedule-status-invalid",
      action: "organizer_schedule_status",
      payload: { dataset: "formal_memory" },
    });
  assert.equal(organizerScheduleStatusWithExtraField.status, "rejected");

  const organizationMembershipQuery = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-organization-memberships",
    action: "business_query",
    payload: {
      dataset: "social_organization_memberships",
      organization_id: "organization_family_01",
      query_text: null,
      limit: 50,
      offset: 0,
      max_output_bytes: 40_000,
    },
  });
  assert.equal(organizationMembershipQuery.status, "accepted");

  const missingOrganizationId = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-organization-memberships-missing-id",
    action: "business_query",
    payload: {
      dataset: "social_organization_memberships",
      query_text: null,
      limit: 50,
      offset: 0,
      max_output_bytes: 40_000,
    },
  });
  assert.equal(missingOrganizationId.status, "rejected");

  const organizationIdOnUnrelatedDataset = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-unrelated-organization-id",
    action: "business_query",
    payload: {
      dataset: "formal_memory",
      organization_id: "organization_family_01",
      query_text: null,
      limit: 50,
      offset: 0,
      max_output_bytes: 40_000,
    },
  });
  assert.equal(organizationIdOnUnrelatedDataset.status, "rejected");

  const dailyRun = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-daily-run",
    action: "run_once",
    payload: {
      task_kind: "daily_cognition_and_temporary_knowledge",
      period_key: "2026-08-26",
    },
  });
  assert.equal(dailyRun.status, "accepted");

  const sharedSystemLogQuery = decodeXingshiFormalBridgeRequest({
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-shared-system-log-query",
    action: "business_query",
    payload: {
      dataset: "system_log",
      query_text: null,
      limit: 50,
      offset: 0,
      max_output_bytes: 40_000,
    },
  });
  assert.deepEqual(sharedSystemLogQuery, {
    status: "rejected",
    requestId: "request-shared-system-log-query",
    errorCode: "xingshi.formal.bridge.invalid_request",
  });

  for (const ignored of [
    {
      source: "untrusted",
      version: 1,
      request_id: "request-04",
      action: "health",
      payload: {},
    },
    {
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: 2,
      request_id: "request-05",
      action: "health",
      payload: {},
    },
    {
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: 1,
      request_id: "../invalid",
      action: "health",
      payload: {},
    },
    {
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: 1,
      request_id: "request-06",
      action: "health",
      payload: {},
      command: "xingshi.formal.health",
    },
    {
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: 1,
      request_id: "request-07",
      action: "run_once",
      payload: {
        task_kind: "weekly_journal",
        period_key: "x".repeat(64 * 1024),
      },
    },
  ]) {
    assert.deepEqual(decodeXingshiFormalBridgeRequest(ignored), {
      status: "ignored",
    });
  }
});

test("loopback origin and event source must both match exactly", () => {
  const expectedSource = {};
  const expectedOrigin = xingshiFormalBridgeOrigin(
    "http://127.0.0.1:8765/settings#access_token=opaque",
  );
  assert.equal(expectedOrigin, "http://127.0.0.1:8765");
  assert.equal(
    isTrustedXingshiFormalBridgeEvent(
      { source: expectedSource, origin: expectedOrigin },
      expectedSource,
      expectedOrigin,
    ),
    true,
  );
  assert.equal(
    isTrustedXingshiFormalBridgeEvent(
      { source: {}, origin: expectedOrigin },
      expectedSource,
      expectedOrigin,
    ),
    false,
  );
  assert.equal(
    isTrustedXingshiFormalBridgeEvent(
      { source: expectedSource, origin: "http://localhost:8765" },
      expectedSource,
      expectedOrigin,
    ),
    false,
  );

  for (const invalidUrl of [
    "https://127.0.0.1:8765/settings",
    "http://example.com:8765/settings",
    "http://127.0.0.1/settings",
    "http://user:secret@127.0.0.1:8765/settings",
  ]) {
    assert.throws(() => xingshiFormalBridgeOrigin(invalidUrl));
  }
});

test("bridge dispatch correlates responses and never exposes thrown objects", async () => {
  const request: XingshiFormalBridgeRequest = {
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-dispatch",
    action: "run_once",
    payload: {
      task_kind: "monthly_journal",
      period_key: "2026-07",
    },
  };
  const runtime = createXingshiFormalRuntime(
    async <TRequest, TResponse>(
      _tauriCommand: string,
      _protocolCommand: string,
      payload: TRequest,
    ): Promise<TResponse> =>
      ({
        accepted_payload: payload,
      }) as TResponse,
  );
  assert.deepEqual(await dispatchXingshiFormalBridgeRequest(request, runtime), {
    source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-dispatch",
    ok: true,
    result: {
      accepted_payload: {
        task_kind: "monthly_journal",
        period_key: "2026-07",
      },
    },
  });

  const failedRuntime = createXingshiFormalRuntime(
    async <TRequest, TResponse>(
      _tauriCommand: string,
      _protocolCommand: string,
      _payload: TRequest,
    ): Promise<TResponse> => {
      throw {
        code: "private.database.failure",
        sql: "SELECT secret",
        path: "C:\\private\\data",
      };
    },
  );
  const failed = await dispatchXingshiFormalBridgeRequest(
    request,
    failedRuntime,
  );
  assert.deepEqual(failed, {
    source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-dispatch",
    ok: false,
    error_code: "xingshi.formal.bridge.command_failed",
  });
  assert.deepEqual(Object.keys(failed).sort(), [
    "error_code",
    "ok",
    "request_id",
    "source",
    "version",
  ]);
});

test("formal settings and every formal task kind dispatch only to fixed Tauri commands", async () => {
  const calls: Array<
    Readonly<{
      tauriCommand: string;
      protocolCommand: string;
      payload: unknown;
    }>
  > = [];
  const runtime = createXingshiFormalRuntime(
    async <TRequest, TResponse>(
      tauriCommand: string,
      protocolCommand: string,
      payload: TRequest,
    ): Promise<TResponse> => {
      calls.push({ tauriCommand, protocolCommand, payload });
      return {} as TResponse;
    },
  );
  const requests: ReadonlyArray<XingshiFormalBridgeRequest> = [
    {
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: "settings-save",
      action: "settings_update",
      payload: {
        enabled: true,
        timezone_name: "Asia/Hong_Kong",
        expected_revision: 7,
      },
    },
    ...(
      [
        ["weekly_journal", "2026-W30"],
        ["monthly_journal", "2026-06"],
        ["yearly_journal", "2025"],
        ["monthly_backup", "2026-07"],
      ] as const
    ).map(
      ([task_kind, period_key], index): XingshiFormalBridgeRequest => ({
        source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
        version: XINGSHI_FORMAL_BRIDGE_VERSION,
        request_id: `formal-run-${index}`,
        action: "run_once",
        payload: { task_kind, period_key },
      }),
    ),
  ];

  for (const request of requests) {
    const decoded = decodeXingshiFormalBridgeRequest(request);
    assert.equal(decoded.status, "accepted");
    if (decoded.status === "accepted") {
      assert.equal(
        (await dispatchXingshiFormalBridgeRequest(decoded.request, runtime)).ok,
        true,
      );
    }
  }

  assert.deepEqual(
    calls.map(({ tauriCommand, protocolCommand }) => ({
      tauriCommand,
      protocolCommand,
    })),
    [
      XINGSHI_FORMAL_COMMANDS.settings_update,
      XINGSHI_FORMAL_COMMANDS.run_once,
      XINGSHI_FORMAL_COMMANDS.run_once,
      XINGSHI_FORMAL_COMMANDS.run_once,
      XINGSHI_FORMAL_COMMANDS.run_once,
    ],
  );
  assert.equal(
    calls.some(
      ({ tauriCommand, protocolCommand }) =>
        tauriCommand.includes("/api/") || protocolCommand.includes("/api/"),
    ),
    false,
  );
});

test("bridge exposes only Xingshi public error codes from desktop failures", async () => {
  const request: XingshiFormalBridgeRequest = {
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-error-redaction",
    action: "health",
    payload: {},
  };
  const failingRuntime = (code: string) =>
    createXingshiFormalRuntime(
      async <TRequest, TResponse>(
        _tauriCommand: string,
        _protocolCommand: string,
        _payload: TRequest,
      ): Promise<TResponse> => {
        throw new DesktopRuntimeError(code, "private-trace-id");
      },
    );

  assert.deepEqual(
    await dispatchXingshiFormalBridgeRequest(
      request,
      failingRuntime("xingshi.formal_settings_revision_conflict"),
    ),
    {
      source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: "request-error-redaction",
      ok: false,
      error_code: "xingshi.formal_settings_revision_conflict",
    },
  );
  assert.deepEqual(
    await dispatchXingshiFormalBridgeRequest(
      request,
      failingRuntime("private.database.failure"),
    ),
    {
      source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: "request-error-redaction",
      ok: false,
      error_code: "xingshi.formal.bridge.command_failed",
    },
  );
});

test("bridge rejects oversized successful responses", async () => {
  const request: XingshiFormalBridgeRequest = {
    source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-large-response",
    action: "health",
    payload: {},
  };
  const runtime = createXingshiFormalRuntime(
    async <TRequest, TResponse>(
      _tauriCommand: string,
      _protocolCommand: string,
      _payload: TRequest,
    ): Promise<TResponse> =>
      ({
        oversized: "x".repeat(64 * 1024),
      }) as TResponse,
  );
  assert.deepEqual(await dispatchXingshiFormalBridgeRequest(request, runtime), {
    source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: "request-large-response",
    ok: false,
    error_code: "xingshi.formal.bridge.response_too_large",
  });
});
