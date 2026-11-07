import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { createComponentLocalBundleHost } from "../src/components/component-local-bundle-host.js";
import {
  bindComponentLocalBundleSurfaceHost,
  type ComponentLocalBundleSurfaceHost,
} from "../src/components/component-local-bundle-surface.js";
import {
  createComponentLocalBundleComposition,
  startNativeComponentLocalBundleComposition,
} from "../src/platform/component-local-bundle-composition.js";
import type { LocalComponentBundleNativePort } from "../src/platform/component-local-bundle-native.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}
const settle = () => new Promise<void>((resolve) => setImmediate(resolve));

function fixture() {
  const retired = deferred<() => void>();
  const requests = deferred<() => void>();
  const counts = {
    hosts: 0,
    starts: 0,
    disposed: 0,
    retired: 0,
    requests: 0,
    stoppedRetired: 0,
    stoppedRequests: 0,
    bound: 0,
    unbound: 0,
    hidden: 0,
    detached: 0,
  };
  let bound: ComponentLocalBundleSurfaceHost | undefined;
  const native: LocalComponentBundleNativePort = {
    open: async (request) => ({
      surface_ref: "surface.one",
      surface_session_id: request.surface_session_id,
      source_generation: 1,
      native_state: "ready",
      renderer_mounted: true,
    }),
    subscribe: async () => () => {
      counts.detached++;
    },
    layout: async () => {},
    focus: async () => {},
    hide: async () => {
      counts.hidden++;
    },
    subscribeRetired: () => {
      counts.retired++;
      return retired.promise;
    },
    subscribeRequests: () => {
      counts.requests++;
      return requests.promise;
    },
    reply: async () => {},
    notify: async () => {},
  };
  const composition = createComponentLocalBundleComposition({
    createHost: () => {
      counts.hosts++;
      const host = createComponentLocalBundleHost({ native });
      return Object.freeze({
        surface: host.surface,
        start: () => {
          counts.starts++;
          return host.start();
        },
        dispose: () => {
          counts.disposed++;
          return host.dispose();
        },
      });
    },
    bindSurfaceHost: (surface) => {
      const release = bindComponentLocalBundleSurfaceHost(surface);
      counts.bound++;
      bound = surface;
      return () => {
        release();
        counts.unbound++;
        bound = undefined;
      };
    },
  });
  return {
    composition,
    counts,
    native,
    retired,
    requests,
    bound: () => bound,
    readyRetired: () =>
      retired.resolve(() => {
        counts.stoppedRetired++;
      }),
    readyRequests: () =>
      requests.resolve(() => {
        counts.stoppedRequests++;
      }),
  };
}

test("concurrent bootstrap shares one host and binds only after both native listeners are ready", async () => {
  const f = fixture();
  const first = f.composition.start(),
    second = f.composition.start();
  assert.equal(first, second);
  try {
    assert.equal(f.counts.hosts, 1);
    assert.equal(f.counts.starts, 1);
    assert.equal(f.counts.retired, 1);
    assert.equal(f.counts.requests, 0);
    assert.equal(f.bound(), undefined);
    const releaseBeforeReady = bindComponentLocalBundleSurfaceHost(f.native);
    releaseBeforeReady();

    f.readyRetired();
    await settle();
    assert.equal(f.counts.requests, 1);
    assert.equal(f.counts.bound, 0);
    f.readyRequests();
    await first;
    assert.notEqual(f.bound(), undefined);
    assert.throws(() => bindComponentLocalBundleSurfaceHost(f.native), {
      message: "component.local_bundle.surface_host_already_bound",
    });
    assert.equal(f.composition.start(), first);
    assert.equal(f.counts.hosts, 1);
    assert.equal(f.counts.starts, 1);
  } finally {
    f.readyRetired();
    f.readyRequests();
    await f.composition.dispose();
  }
  assert.equal(f.counts.stoppedRetired, 1);
  assert.equal(f.counts.stoppedRequests, 1);
});

test("partial listener failure remains the original failure, releases listeners and never binds or retries", async () => {
  const f = fixture();
  const failure = Object.assign(new Error("native listener denied"), {
    code: "native.listen_denied",
  });
  const startup = f.composition.start();
  const rejected = assert.rejects(startup, (error) => error === failure);
  f.readyRetired();
  await settle();
  f.requests.reject(failure);
  await rejected;
  try {
    assert.equal(f.counts.stoppedRetired, 1);
    assert.equal(f.counts.stoppedRequests, 0);
    assert.equal(f.counts.disposed, 1);
    assert.equal(f.counts.bound, 0);
    assert.equal(f.bound(), undefined);
    assert.equal(f.composition.start(), startup);
    await assert.rejects(f.composition.start(), (error) => error === failure);
    assert.equal(f.counts.hosts, 1);
    assert.equal(f.counts.requests, 1);
    const release = bindComponentLocalBundleSurfaceHost(f.native);
    release();
  } finally {
    await f.composition.dispose();
  }
  assert.equal(f.counts.disposed, 1);
});

test("closing a business view detaches display subscriptions without stopping the owner service", async () => {
  const f = fixture();
  f.readyRetired();
  f.readyRequests();
  await f.composition.start();
  try {
    const surface = f.bound();
    assert.ok(surface);
    const detachView = await surface.subscribe(() => {});
    detachView();
    await surface.hide("surface.one", "session.one");
    assert.equal(f.counts.detached, 1);
    assert.equal(f.counts.hidden, 1);
    assert.equal(f.counts.disposed, 0);
    assert.equal(f.counts.unbound, 0);
    assert.equal(f.counts.stoppedRetired, 0);
    assert.equal(f.counts.stoppedRequests, 0);
    await f.composition.start();
    assert.equal(f.counts.hosts, 1);
    assert.equal(f.bound(), surface);
  } finally {
    await f.composition.dispose();
  }
});

test("explicit owner teardown releases the real surface binding exactly once and cannot restart", async () => {
  const f = fixture();
  f.readyRetired();
  f.readyRequests();
  await f.composition.start();
  const first = f.composition.dispose(),
    second = f.composition.dispose();
  assert.equal(first, second);
  await first;
  assert.equal(f.bound(), undefined);
  assert.equal(f.counts.disposed, 1);
  assert.equal(f.counts.unbound, 1);
  assert.equal(f.counts.stoppedRetired, 1);
  assert.equal(f.counts.stoppedRequests, 1);
  const release = bindComponentLocalBundleSurfaceHost(f.native);
  release();
  await assert.rejects(f.composition.start(), {
    message: "component.local_bundle.composition_disposed",
  });
  assert.equal(f.counts.hosts, 1);
  assert.equal(f.counts.bound, 1);
});

test("owner teardown during startup waits for late listeners and never installs a surface host", async () => {
  const f = fixture();
  const startup = f.composition.start();
  const rejected = assert.rejects(startup, {
    message: "component.local_bundle.composition_disposed",
  });
  let drained = false;
  const teardown = f.composition.dispose().then(() => {
    drained = true;
  });
  await settle();
  assert.equal(drained, false);
  assert.equal(f.counts.disposed, 1);
  f.readyRetired();
  await settle();
  assert.equal(f.counts.stoppedRetired, 1);
  assert.equal(f.counts.requests, 1);
  assert.equal(drained, false);
  assert.equal(f.counts.bound, 0);
  f.readyRequests();
  await Promise.all([rejected, teardown]);
  assert.equal(drained, true);
  assert.equal(f.counts.stoppedRequests, 1);
  assert.equal(f.counts.bound, 0);
  assert.equal(f.counts.unbound, 0);
});

test("surface binding failure disposes the started host and remains a failed startup", async () => {
  const failure = new Error("surface assembly failed");
  let disposed = 0;
  const f = fixture();
  const composition = createComponentLocalBundleComposition({
    createHost: () => ({
      surface: f.native,
      start: async () => {},
      dispose: async () => {
        disposed++;
      },
    }),
    bindSurfaceHost: () => {
      throw failure;
    },
  });
  const startup = composition.start();
  await assert.rejects(startup, (error) => error === failure);
  assert.equal(disposed, 1);
  assert.equal(composition.start(), startup);
  await composition.dispose();
  assert.equal(disposed, 1);
});

test("startup preserves its original failure even when host cleanup also fails", async () => {
  const failure = new Error("native startup failed");
  const f = fixture();
  const composition = createComponentLocalBundleComposition({
    createHost: () => ({
      surface: f.native,
      start: async () => {
        throw failure;
      },
      dispose: async () => {
        throw new Error("native cleanup failed");
      },
    }),
    bindSurfaceHost: () => {
      assert.fail("failed host must not be installed");
    },
  });
  await assert.rejects(composition.start(), (error) => error === failure);
});

test("disposing an unstarted owner never creates a host", async () => {
  const f = fixture();
  await f.composition.dispose();
  await assert.rejects(f.composition.start(), {
    message: "component.local_bundle.composition_disposed",
  });
  assert.equal(f.counts.hosts, 0);
  assert.equal(f.counts.disposed, 0);
  assert.equal(f.counts.bound, 0);
});

test("production bootstrap is inert in browser previews and auxiliary native windows", async () => {
  const windowDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "window",
  );
  const tauriDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "isTauri",
  );
  const commands: string[] = [];
  Object.defineProperty(globalThis, "window", {
    value: {},
    configurable: true,
  });
  Object.defineProperty(globalThis, "isTauri", {
    value: false,
    configurable: true,
  });
  mockIPC((command) => {
    commands.push(command);
  });
  try {
    await startNativeComponentLocalBundleComposition();
    Object.defineProperty(globalThis, "isTauri", {
      value: true,
      configurable: true,
    });
    for (const label of [
      "live2d",
      "live2d-bubble-reply",
      "live2d-bubble-status",
      "component-local-realm",
    ]) {
      mockWindows(label);
      await startNativeComponentLocalBundleComposition();
    }
    assert.deepEqual(commands, []);
  } finally {
    clearMocks();
    if (windowDescriptor)
      Object.defineProperty(globalThis, "window", windowDescriptor);
    else Reflect.deleteProperty(globalThis, "window");
    if (tauriDescriptor)
      Object.defineProperty(globalThis, "isTauri", tauriDescriptor);
    else Reflect.deleteProperty(globalThis, "isTauri");
  }
});
