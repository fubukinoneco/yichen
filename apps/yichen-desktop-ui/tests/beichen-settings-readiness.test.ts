import assert from "node:assert/strict";
import test from "node:test";
import {
  type BeichenSettingsState,
  watchBeichenSettingsFrontend,
} from "../src/components/settings/beichen/settings-readiness.js";
import type { BeichenRuntimeStatus } from "../src/platform/beichen-runtime.js";
import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";

const ready: BeichenRuntimeStatus = {
  phase: "normal_ready",
  person_id: "person-01",
  identity_epoch: 1,
  worker_generation: 2,
  worker_mode: "normal",
  diagnostic_code: null,
  incident: null,
  retryable: false,
};
const url = "http://127.0.0.1:8765/settings#access_token=test";

async function observe(options: {
  statuses?: Array<BeichenRuntimeStatus | Error>;
  frontends?: Array<string | Error>;
  duration?: number;
  cancelDuringLoad?: boolean;
}) {
  const published: BeichenSettingsState[] = [];
  const pauses: number[] = [];
  let now = 0;
  let current = true;
  let loads = 0;
  let reads = 0;
  const statuses = [...(options.statuses ?? [ready])];
  const frontends = [...(options.frontends ?? [url])];
  await watchBeichenSettingsFrontend("person-01", {
    readStatus: async () => {
      reads += 1;
      const value = statuses.length > 1 ? statuses.shift()! : statuses[0]!;
      if (value instanceof Error) throw value;
      return value;
    },
    loadFrontend: async () => {
      loads += 1;
      if (options.cancelDuringLoad) current = false;
      const value = frontends.length > 1 ? frontends.shift()! : frontends[0]!;
      if (value instanceof Error) throw value;
      return value;
    },
    isCurrent: () => current,
    publish: (value) => published.push(value),
    pause: async (delay) => {
      pauses.push(delay);
      now += delay;
      if (now >= (options.duration ?? 10_000)) current = false;
    },
    now: () => now,
  });
  return { published, pauses, reads, loads };
}

test("initial frontend warmup never flashes unavailable and loads once after ready", async () => {
  const result = await observe({
    frontends: [new Error("beichen.not_ready"), url],
  });
  assert.deepEqual(
    result.published.map((value) => value.kind),
    ["checking", "frontend_loading", "ready"],
  );
  assert.equal(result.loads, 2);
  assert.deepEqual(result.pauses, [1500, 3000, 3000, 3000]);
});

test("cold opening publishes safe progress before any delayed runtime read or iframe load", async () => {
  let release!: (value: BeichenRuntimeStatus) => void;
  const firstStatus = new Promise<BeichenRuntimeStatus>((resolve) => { release = resolve; });
  const published: BeichenSettingsState[] = [];
  const pauses: number[] = [];
  let reads = 0, loads = 0, current = true;
  const watch = watchBeichenSettingsFrontend("person-01", {
    readStatus: () => ++reads === 1 ? firstStatus : Promise.resolve(ready),
    loadFrontend: async () => { loads += 1; assert.equal(reads, 2); return url; },
    isCurrent: () => current,
    publish: (value) => published.push(value),
    pause: async (delay) => {
      pauses.push(delay);
      assert.ok(pauses.length <= 2);
      if (delay === 3_000) current = false;
    },
    now: () => 0,
  });
  assert.deepEqual(published, [{ kind: "checking" }]);
  assert.equal(loads, 0);
  release({ ...ready, phase: "loading_normal", bootstrap_stage: "loading_components" });
  await watch;
  assert.deepEqual(published.map((value) => value.kind), ["checking", "runtime", "frontend_loading", "ready"]);
  const loading = published[1];
  assert.ok(loading?.kind === "runtime");
  assert.equal(loading.status.bootstrap_stage, "loading_components");
  assert.equal(loads, 1);
  assert.deepEqual(pauses, [750, 3000]);
});

test("a transient runtime read does not unmount or reload the ready iframe", async () => {
  const result = await observe({
    statuses: [ready, new Error("beichen.runtime_status_unavailable"), ready],
  });
  assert.equal(result.loads, 1);
  assert.equal(
    result.published.filter((value) => value.kind === "ready").length,
    1,
  );
  assert.ok(!result.published.some((value) => value.kind === "status_failed"));
});

test("normal-ready frontend busy recovers through read-only polling without a false runtime failure", async () => {
  const busy = () => new DesktopRuntimeError("beichen.operation_busy", "synthetic-busy");
  const transient = await observe({ frontends: [busy(), url] });
  assert.deepEqual(transient.published.map((value) => value.kind), [
    "checking", "frontend_loading", "ready",
  ]);
  assert.equal(transient.loads, 2);

  const persistent = await observe({
    frontends: [busy(), busy(), busy(), busy(), busy(), url],
    duration: 12_000,
  });
  assert.deepEqual(persistent.published.map((value) => value.kind), [
    "checking", "frontend_loading", "frontend_failed", "ready",
  ]);
  const failure = persistent.published[2];
  assert.ok(failure?.kind === "frontend_failed");
  assert.equal(failure.code, "beichen.operation_busy");
  assert.equal(failure.status.phase, "normal_ready");
  assert.ok(!("url" in failure));
  const recovered = persistent.published.at(-1);
  assert.ok(recovered?.kind === "ready");
  assert.equal(recovered.url, url);
  assert.equal(recovered.status.worker_generation, ready.worker_generation);
  assert.equal(persistent.loads, 6);
  assert.deepEqual(persistent.pauses, [1500, 1500, 1500, 1500, 1500, 3000, 3000]);
});

test("persistent status and frontend errors remain actionable after bounded grace", async () => {
  const status = await observe({
    statuses: [new Error("beichen.runtime_status_unavailable")],
  });
  const frontend = await observe({
    frontends: [new Error("beichen.not_ready")],
  });
  assert.equal(status.loads, 0);
  assert.equal(status.published.at(-1)?.kind, "status_failed");
  assert.equal(frontend.published.at(-1)?.kind, "frontend_failed");
  assert.deepEqual(status.pauses.slice(0, 4), [500, 1000, 2000, 3000]);
});

test("identity changes remove the old iframe immediately, then acquire a new URL", async () => {
  const result = await observe({
    statuses: [ready, { ...ready, person_id: "other" }, ready],
  });
  assert.deepEqual(
    result.published.map((value) => value.kind),
    [
      "checking",
      "frontend_loading",
      "ready",
      "identity_wait",
      "frontend_loading",
      "ready",
    ],
  );
  const wait = result.published.find((value) => value.kind === "identity_wait");
  assert.equal(wait?.timedOut, false);
  assert.equal(result.loads, 2);
});

test("persistent wrong identity is reported rather than waiting forever", async () => {
  const result = await observe({
    statuses: [{ ...ready, person_id: "other" }],
  });
  assert.equal(result.loads, 0);
  const last = result.published.at(-1);
  assert.ok(last?.kind === "identity_wait" && last.timedOut);
});

test("generation changes reload once and never retain the obsolete iframe", async () => {
  const result = await observe({
    statuses: [ready, { ...ready, worker_generation: 3 }],
  });
  assert.equal(result.loads, 2);
  assert.deepEqual(
    result.published.map((value) => value.kind),
    ["checking", "frontend_loading", "ready", "frontend_loading", "ready"],
  );
});

test("known failed runtime is not hidden behind the transient grace", async () => {
  const result = await observe({ statuses: [{ ...ready, phase: "failed" }] });
  assert.equal(result.loads, 0);
  assert.equal(result.published[1]?.kind, "runtime");
});

test("unmount during URL loading discards the late result and stops polling", async () => {
  const result = await observe({ cancelDuringLoad: true });
  assert.equal(result.reads, 1);
  assert.equal(result.loads, 1);
  assert.equal(result.pauses.length, 0);
  assert.ok(!result.published.some((value) => value.kind === "ready"));
});
