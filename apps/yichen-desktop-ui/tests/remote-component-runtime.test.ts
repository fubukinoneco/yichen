import assert from "node:assert/strict";
import test from "node:test";
import type {
  ComponentInstanceCreateResult,
  WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { RemoteComponentRuntime } from "../src/platform/remote-component-runtime.js";

const person = "a".repeat(64);
const catalog = { generation: 1, catalog_hash: "b".repeat(64) };
function page(workspace = "1".repeat(32)): WorkspacePageDeclaration {
  return {
    schema_version: 1,
    workspace_id: workspace,
    display_name: "Remote",
    kind: "server",
    public_description: null,
    fixed_modules: [],
    channels: [],
    missing_components: [],
    components: [
      {
        component_id: "example.notes",
        required_version: "1.0.0",
        display_name: "Notes",
        default_view_id: "notes.main",
        availability: "available",
        service_mode: "workspace_service",
      },
    ],
  };
}
function created(
  request: WorkspaceRemoteCapabilityInvokeRequest,
): WorkspaceRemoteCapabilityInvokeResult {
  return {
    content_id: request.content_id,
    action: request.action,
    data: {
      status: "created",
      instance: {
        contract_version: 1,
        instance_id: `network-instance-${"c".repeat(32)}`,
        component_id: request.content_id,
        component_version: "1.0.0",
        person_id: person,
        workspace_id: request.workspace_id,
        desktop_session_id: request.arguments.client_session_id,
        instance_label: null,
        state: "active",
        revision: 1,
        created_at_unix_ms: 1,
      },
      dependencies: {},
    },
  };
}
function isCode(code: string) {
  return (error: unknown) =>
    error instanceof DesktopRuntimeError && error.code === code;
}

function requireInstance(result: ComponentInstanceCreateResult) {
  assert.ok(result.instance);
  return result.instance;
}

test("future service slots travel with known ones, without authorizing a local-only slot", async () => {
  const enabled = page();
  const first = enabled.components[0]!;
  enabled.components.unshift({ ...first, component_id: "future.canvas", required_version: "3.2.1" });
  const result = {
    catalog,
    components: enabled.components.map(slot => ({
      component_id: slot.component_id, component_version: slot.required_version, service_mode: "workspace_service",
    })),
  };
  const runtime = new RemoteComponentRuntime({
    invoke: async request => ({ content_id: request.content_id, action: request.action, data: result }),
  });
  runtime.bindContext(person, enabled);
  assert.deepEqual(await runtime.catalog(), result);
  runtime.bindContext(person, { ...enabled, components: [enabled.components[0]!, { ...first, service_mode: "local_only" }] }, true);
  await assert.rejects(runtime.catalog(), isCode("remote.capability_response_binding_invalid"));
});

test("remote creation is session-scoped, reusable across workspace switches and never falls back to local instances", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      requests.push(request);
      return created(request);
    },
  });
  runtime.bindContext(person, page());
  const first = await runtime.create(catalog, "example.notes");
  assert.ok(first.instance);
  const nonce = requests[0]?.arguments.client_session_id;
  assert.equal(requests[0]?.arguments.mutation_sequence, 1);
  runtime.bindContext(person, page("2".repeat(32)));
  assert.equal(runtime.list().instances.length, 0);
  await assert.rejects(
    runtime.invokeInstance(
      first.instance.instance_id,
      "component.content_get",
      {},
      "read_only",
    ),
    isCode("remote.request_context_changed"),
  );
  runtime.bindContext(person, page());
  assert.equal(runtime.list().instances.length, 1);
  await runtime.create(catalog, "example.notes");
  assert.equal(requests[1]?.arguments.client_session_id, nonce);
  assert.equal(requests[1]?.arguments.mutation_sequence, 2);
  assert.equal("person_id" in (requests[0]?.arguments ?? {}), false);
  assert.equal("device_id" in (requests[0]?.arguments ?? {}), false);
});

test("late creation from an ABA workspace switch cannot enter the new projection", async () => {
  let complete!: (value: WorkspaceRemoteCapabilityInvokeResult) => void;
  let submitted!: WorkspaceRemoteCapabilityInvokeRequest;
  const runtime = new RemoteComponentRuntime({
    invoke: (request) => {
      submitted = request;
      return new Promise((resolve) => {
        complete = resolve;
      });
    },
  });
  runtime.bindContext(person, page());
  const pending = runtime.create(catalog, "example.notes");
  await new Promise<void>((resolve) => setImmediate(resolve));
  runtime.bindContext(person, page("2".repeat(32)));
  runtime.bindContext(person, page());
  complete(created(submitted));
  await assert.rejects(pending, isCode("remote.request_context_changed"));
  assert.equal(runtime.list().instances.length, 0);
});

test("renewing the same login invalidates old instance and binding routes", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      requests.push(request);
      return created(request);
    },
  });
  runtime.bindContext(person, page());
  const createdResult = await runtime.create(catalog, "example.notes");
  const instance = requireInstance(createdResult);
  runtime.bindContext(person, page(), true);
  assert.deepEqual(runtime.list().instances, []);
  await assert.rejects(
    runtime.invokeInstance(
      instance.instance_id,
      "component.content_get",
      {},
      "read_only",
    ),
    isCode("remote.component_instance_unavailable"),
  );
  assert.equal(runtime.isRemoteInstance(instance.instance_id), true);
  assert.equal(runtime.isRemoteBinding("network-view-binding-old"), true);
  await assert.rejects(
    runtime.release("network-view-binding-old", 1),
    isCode("remote.component_instance_unavailable"),
  );
  await runtime.create(catalog, "example.notes");
  assert.notEqual(
    requests[0]?.arguments.client_session_id,
    requests[1]?.arguments.client_session_id,
  );
  assert.equal(requests[1]?.arguments.mutation_sequence, 1);
});

test("same-server account renewal fences a late instance creation before it can repopulate the cache", async () => {
  let complete!: () => void;
  const runtime = new RemoteComponentRuntime({
    invoke: (request) =>
      new Promise((resolve) => {
        complete = () => resolve(created(request));
      }),
  });
  runtime.bindContext(person, page());
  const pending = runtime.create(catalog, "example.notes");
  await new Promise<void>((resolve) => setImmediate(resolve));
  runtime.bindContext(person, page(), true);
  complete();
  await assert.rejects(pending, isCode("remote.request_context_changed"));
  assert.deepEqual(runtime.list().instances, []);
});

test("mutations serialize monotonically without heartbeat requests or a poisoned queue", async () => {
  let active = 0;
  let maximum = 0;
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      active += 1;
      maximum = Math.max(maximum, active);
      requests.push(request);
      await new Promise<void>((resolve) => setImmediate(resolve));
      active -= 1;
      if (request.action === "component.instance_create")
        return created(request);
      if (request.arguments.mutation_sequence === 2)
        throw new DesktopRuntimeError("remote.connection_failed", "fixture");
      return {
        content_id: request.content_id,
        action: request.action,
        data: {},
      };
    },
  });
  runtime.bindContext(person, page());
  const instance = requireInstance(
    await runtime.create(catalog, "example.notes"),
  );
  const failed = runtime.invokeInstance(
    instance.instance_id,
    "component.content_publish",
    {},
    "mutation",
  );
  const success = runtime.invokeInstance(
    instance.instance_id,
    "component.content_publish",
    {},
    "mutation",
  );
  await assert.rejects(failed, isCode("remote.connection_failed"));
  await success;
  assert.equal(maximum, 1);
  assert.deepEqual(
    requests.map((request) => request.arguments.mutation_sequence),
    [1, 2, 3],
  );
  assert.equal(
    new Set(requests.map((request) => request.idempotency_key)).size,
    3,
  );
});

test("local-only declarations and out-of-scope remote creation responses are rejected", async () => {
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      const result = created(request);
      requireInstance(
        result.data as ComponentInstanceCreateResult,
      ).workspace_id = "2".repeat(32);
      return result;
    },
  });
  const privatePage = page();
  assert.ok(privatePage.components[0]);
  privatePage.components[0].service_mode = "local_only";
  runtime.bindContext(person, privatePage);
  await assert.rejects(
    runtime.create(catalog, "example.notes"),
    isCode("remote.component_unavailable"),
  );
  runtime.bindContext(person, page());
  await assert.rejects(
    runtime.create(catalog, "example.notes"),
    isCode("remote.capability_response_binding_invalid"),
  );
  assert.equal(runtime.list().instances.length, 0);
});

test("best-effort cleanup closes inactive workspace sessions without blocking callers", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      requests.push(request);
      return request.action === "component.instance_create"
        ? created(request)
        : { content_id: request.content_id, action: request.action, data: {} };
    },
  });
  runtime.bindContext(person, page());
  await runtime.create(catalog, "example.notes");
  runtime.bindContext(person, page("2".repeat(32)));
  assert.equal(runtime.closeAll(), undefined);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(requests[1]?.action, "component.session_close");
  assert.equal(requests[1]?.workspace_id, page().workspace_id);
  assert.equal(requests[1]?.arguments.mutation_sequence, 2);
  runtime.bindContext(person, page());
  assert.equal(runtime.list().instances.length, 0);
});

test("expired server instances discard their routes and reopen with a new session", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      requests.push(request);
      if (request.action !== "component.instance_create")
        throw new DesktopRuntimeError(
          "remote.component_access_denied",
          "fixture",
        );
      return created(request);
    },
  });
  runtime.bindContext(person, page());
  const instance = requireInstance(
    await runtime.create(catalog, "example.notes"),
  );
  await assert.rejects(
    runtime.invokeInstance(
      instance.instance_id,
      "component.content_get",
      {},
      "read_only",
    ),
    isCode("remote.component_access_denied"),
  );
  assert.equal(runtime.list().instances.length, 0);
  await runtime.create(catalog, "example.notes");
  assert.notEqual(
    requests[0]?.arguments.client_session_id,
    requests[2]?.arguments.client_session_id,
  );
  assert.equal(requests[2]?.arguments.mutation_sequence, 1);
});

test("remote activation rejects bindings that could route into local IPC", async () => {
  const runtime = new RemoteComponentRuntime({
    invoke: async (request) => {
      if (request.action === "component.instance_create")
        return created(request);
      return {
        content_id: request.content_id,
        action: request.action,
        data: {
          binding_id: "view-binding-local",
          instance_id: `network-instance-${"c".repeat(32)}`,
          component_id: request.content_id,
          desktop_session_id: request.arguments.client_session_id,
          logical_desktop_id: "desktop.main",
          view_id: "notes.main",
          viewport_style_id: "standard",
        },
      };
    },
  });
  runtime.bindContext(person, page());
  const instance = requireInstance(
    await runtime.create(catalog, "example.notes"),
  );
  await assert.rejects(
    runtime.activate(
      instance.instance_id,
      1,
      "notes.main",
      "desktop.main",
      "standard",
    ),
    isCode("remote.capability_response_binding_invalid"),
  );
});
