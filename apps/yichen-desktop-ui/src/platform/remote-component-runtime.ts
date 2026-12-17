import type {
  ComponentCatalogSnapshot,
  ComponentInstanceCreateResult,
  ComponentInstanceRecord,
  ComponentViewBinding,
  RemoteRequestEffect,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "./ipc-client.js";
import {
  remoteCapabilityRuntime,
  type WorkspaceCapabilityRuntimePort,
} from "./remote-capability-runtime.js";

type Route = Readonly<{
  workspaceId: string;
  componentId: string;
  clientSessionId: string;
  ownerId: string;
}>;

export class RemoteComponentRuntime {
  #owner: string | null = null;
  #page: WorkspacePageDeclaration | null = null;
  #epoch = 0;
  readonly #sessions = new Map<string, string>();
  readonly #instances = new Map<
    string,
    { route: Route; record: ComponentInstanceRecord }
  >();
  readonly #bindings = new Map<
    string,
    { route: Route; binding: ComponentViewBinding }
  >();
  readonly #mutations = new Map<string, Promise<unknown>>();
  readonly #sequences = new Map<string, number>();

  constructor(
    readonly transport: WorkspaceCapabilityRuntimePort = remoteCapabilityRuntime,
  ) {}

  bindContext(
    owner: string | null,
    page: WorkspacePageDeclaration | null,
    renewSession = false,
  ): void {
    const remote = page?.kind === "local_personal" ? null : page;
    if (owner !== this.#owner || renewSession) {
      this.#sessions.clear();
      this.#instances.clear();
      this.#bindings.clear();
      this.#sequences.clear();
    }
    if (
      owner !== this.#owner ||
      remote?.workspace_id !== this.#page?.workspace_id ||
      renewSession
    )
      this.#epoch += 1;
    this.#owner = owner;
    this.#page = remote;
  }

  get active(): boolean {
    return this.#page !== null && this.#owner !== null;
  }
  isRemoteInstance(id: string): boolean {
    return id.startsWith("network-instance-");
  }
  isRemoteBinding(id: string): boolean {
    return id.startsWith("network-view-binding-");
  }

  #route(componentId: string): Route {
    const page = this.#page;
    if (
      !this.#owner ||
      !page?.components.some(
        (component) =>
          component.component_id === componentId &&
          component.availability === "available" &&
          component.service_mode === "workspace_service",
      )
    ) {
      throw new DesktopRuntimeError(
        "remote.component_unavailable",
        "remote-component",
      );
    }
    const key = `${this.#owner}\0${page.workspace_id}\0${componentId}`;
    let clientSessionId = this.#sessions.get(key);
    if (!clientSessionId) {
      clientSessionId = globalThis.crypto.randomUUID().replaceAll("-", "");
      this.#sessions.set(key, clientSessionId);
    }
    return {
      ownerId: this.#owner,
      workspaceId: page.workspace_id,
      componentId,
      clientSessionId,
    };
  }

  #invoke<T>(
    route: Route,
    action: string,
    request: unknown,
    effect: RemoteRequestEffect,
  ): Promise<T> {
    const epoch = this.#epoch;
    if (effect === "read_only")
      return this.#exchange(route, action, request, effect, epoch);
    const key = `${route.ownerId}\0${route.workspaceId}\0${route.componentId}\0${route.clientSessionId}`;
    const operation = (this.#mutations.get(key) ?? Promise.resolve())
      .catch(() => undefined)
      .then(() => {
        if (epoch !== this.#epoch && action !== "component.session_close")
          throw new DesktopRuntimeError(
            "remote.request_context_changed",
            "remote-component",
          );
        const sequence = (this.#sequences.get(key) ?? 0) + 1;
        if (!Number.isSafeInteger(sequence))
          throw new DesktopRuntimeError(
            "remote.component_session_closed",
            "remote-component",
          );
        this.#sequences.set(key, sequence);
        return this.#exchange<T>(
          route,
          action,
          request,
          effect,
          epoch,
          sequence,
        );
      });
    this.#mutations.set(key, operation);
    void operation
      .finally(() => {
        if (this.#mutations.get(key) === operation) this.#mutations.delete(key);
      })
      .catch(() => undefined);
    return operation;
  }

  async #exchange<T>(
    route: Route,
    action: string,
    request: unknown,
    effect: RemoteRequestEffect,
    epoch: number,
    sequence?: number,
  ): Promise<T> {
    const cleanup = action === "component.session_close";
    if (
      route.ownerId !== this.#owner ||
      (!cleanup && route.workspaceId !== this.#page?.workspace_id)
    ) {
      throw new DesktopRuntimeError(
        "remote.request_context_changed",
        "remote-component",
      );
    }
    const result = await this.transport.invoke({
      workspace_id: route.workspaceId,
      content_id: route.componentId,
      action,
      effect,
      ...(effect === "mutation"
        ? {
            idempotency_key: globalThis.crypto.randomUUID().replaceAll("-", ""),
          }
        : {}),
      arguments: {
        client_session_id: route.clientSessionId,
        ...(sequence === undefined ? {} : { mutation_sequence: sequence }),
        ...(request === undefined ? {} : { request }),
      },
    });
    if (
      route.ownerId !== this.#owner ||
      (!cleanup &&
        (epoch !== this.#epoch ||
          route.workspaceId !== this.#page?.workspace_id))
    ) {
      throw new DesktopRuntimeError(
        "remote.request_context_changed",
        "remote-component",
      );
    }
    if (result.content_id !== route.componentId || result.action !== action) {
      throw new DesktopRuntimeError(
        "remote.capability_response_binding_invalid",
        "remote-component",
      );
    }
    return result.data as T;
  }

  async catalog(): Promise<ComponentCatalogSnapshot> {
    const first = this.#page?.components.find(
      (component) =>
        component.availability === "available" &&
        component.service_mode === "workspace_service",
    );
    if (!first)
      return {
        catalog: {
          generation: 1,
          catalog_hash:
            "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
        },
        components: [],
      };
    const result = await this.#invoke<ComponentCatalogSnapshot>(
      this.#route(first.component_id),
      "component.catalog",
      undefined,
      "read_only",
    );
    if (
      result.components.some(
        (component) =>
          component.service_mode !== "workspace_service" ||
          !this.#page?.components.some(
            (slot) =>
              slot.component_id === component.component_id &&
              slot.required_version === component.component_version &&
              slot.service_mode === "workspace_service" &&
              slot.availability === "available",
          ),
      )
    ) {
      throw new DesktopRuntimeError(
        "remote.capability_response_binding_invalid",
        "remote-component",
      );
    }
    return result;
  }

  list(): { instances: ComponentInstanceRecord[] } {
    return {
      instances: [...this.#instances.values()]
        .filter(
          ({ route }) =>
            route.ownerId === this.#owner &&
            route.workspaceId === this.#page?.workspace_id,
        )
        .map(({ record }) => record),
    };
  }

  async create(
    catalog: ComponentCatalogSnapshot["catalog"],
    componentId: string,
    createNew = false,
  ): Promise<ComponentInstanceCreateResult> {
    if (createNew)
      this.#sessions.delete(
        `${this.#owner}\0${this.#page?.workspace_id}\0${componentId}`,
      );
    const route = this.#route(componentId);
    const result = await this.#invoke<ComponentInstanceCreateResult>(
      route,
      "component.instance_create",
      { catalog, component_id: componentId },
      "mutation",
    );
    if (result.instance !== null) {
      const record = result.instance;
      if (
        !this.isRemoteInstance(record.instance_id) ||
        record.person_id !== route.ownerId ||
        record.workspace_id !== route.workspaceId ||
        record.component_id !== componentId ||
        record.desktop_session_id !== route.clientSessionId
      ) {
        throw new DesktopRuntimeError(
          "remote.capability_response_binding_invalid",
          "remote-component",
        );
      }
      this.#instances.set(record.instance_id, { route, record });
    }
    return result;
  }

  async invokeInstance<T>(
    id: string,
    action: string,
    request: unknown,
    effect: RemoteRequestEffect,
  ): Promise<T> {
    const entry = this.#instances.get(id);
    if (!entry)
      return Promise.reject(
        new DesktopRuntimeError(
          "remote.component_instance_unavailable",
          "remote-component",
        ),
      );
    try {
      return await this.#invoke<T>(entry.route, action, request, effect);
    } catch (error) {
      if (
        error instanceof DesktopRuntimeError &&
        [
          "remote.component_access_denied",
          "remote.component_session_closed",
        ].includes(error.code)
      )
        this.#forgetInstance(id, entry.route);
      throw error;
    }
  }

  async activate(
    id: string,
    expectedRevision: number,
    viewId: string,
    logicalDesktopId: string,
    viewportStyleId: string,
  ): Promise<ComponentViewBinding> {
    const binding = await this.invokeInstance<ComponentViewBinding>(
      id,
      "component.view_activate",
      {
        instance_id: id,
        expected_instance_revision: expectedRevision,
        view_id: viewId,
        logical_desktop_id: logicalDesktopId,
        viewport_style_id: viewportStyleId,
      },
      "mutation",
    );
    const entry = this.#instances.get(id);
    if (
      !entry ||
      !this.isRemoteBinding(binding.binding_id) ||
      binding.instance_id !== id ||
      binding.component_id !== entry.route.componentId ||
      binding.desktop_session_id !== entry.route.clientSessionId ||
      binding.logical_desktop_id !== logicalDesktopId ||
      binding.view_id !== viewId ||
      binding.viewport_style_id !== viewportStyleId
    ) {
      throw new DesktopRuntimeError(
        "remote.capability_response_binding_invalid",
        "remote-component",
      );
    }
    this.#bindings.set(binding.binding_id, { route: entry.route, binding });
    return binding;
  }

  async release(
    bindingId: string,
    expectedRevision: number,
  ): Promise<ComponentViewBinding> {
    const entry = this.#bindings.get(bindingId);
    if (!entry)
      throw new DesktopRuntimeError(
        "remote.component_instance_unavailable",
        "remote-component",
      );
    const released = await this.#invoke<ComponentViewBinding>(
      entry.route,
      "component.view_release",
      { binding_id: bindingId, expected_binding_revision: expectedRevision },
      "mutation",
    );
    if (
      released.binding_id !== bindingId ||
      released.instance_id !== entry.binding.instance_id ||
      released.desktop_session_id !== entry.route.clientSessionId
    ) {
      throw new DesktopRuntimeError(
        "remote.capability_response_binding_invalid",
        "remote-component",
      );
    }
    this.#bindings.delete(bindingId);
    return released;
  }

  async close(id: string): Promise<ComponentInstanceRecord> {
    const entry = this.#instances.get(id);
    if (!entry)
      throw new DesktopRuntimeError(
        "remote.component_instance_unavailable",
        "remote-component",
      );
    await this.#invoke(
      entry.route,
      "component.instance_close",
      { instance_id: id },
      "mutation",
    );
    this.#forgetInstance(id, entry.route);
    return {
      ...entry.record,
      state: "destroyed",
      revision: entry.record.revision + 1,
    };
  }

  #forgetInstance(id: string, route: Route): void {
    this.#instances.delete(id);
    for (const [bindingId, binding] of this.#bindings)
      if (binding.binding.instance_id === id) this.#bindings.delete(bindingId);
    const key = `${route.ownerId}\0${route.workspaceId}\0${route.componentId}`;
    if (this.#sessions.get(key) === route.clientSessionId)
      this.#sessions.delete(key);
    // Keep sequencing until any already queued operation has settled.
    const sequenceKey = `${key}\0${route.clientSessionId}`;
    void (this.#mutations.get(sequenceKey) ?? Promise.resolve())
      .finally(() => this.#sequences.delete(sequenceKey))
      .catch(() => undefined);
  }

  closeAll(): void {
    const routes = new Map<string, Route>();
    for (const { route } of this.#instances.values())
      routes.set(`${route.workspaceId}\0${route.clientSessionId}`, route);
    for (const route of routes.values()) {
      // Best effort only: offline hosts reclaim these independently after 24 hours.
      void this.#invoke(route, "component.session_close", undefined, "mutation")
        .then(() => {
          for (const [id, entry] of this.#instances)
            if (
              entry.route.clientSessionId === route.clientSessionId &&
              entry.route.workspaceId === route.workspaceId
            )
              this.#forgetInstance(id, entry.route);
        })
        .catch(() => undefined);
    }
  }
}

export const remoteComponentRuntime = new RemoteComponentRuntime();
