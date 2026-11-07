import { spawn, spawnSync } from "node:child_process";
import {
  mkdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const toolRoot = path.dirname(fileURLToPath(import.meta.url));
const workspaceRoot = path.resolve(toolRoot, "../..");
const defaults = {
  exe: path.join(workspaceRoot, "target/debug/yichen-desktop.exe"),
  model: path.join(
    workspaceRoot,
    "assets/ai-avatar/vrm/default/VRM1_Constraint_Twist_Sample.vrm",
  ),
  output: path.join(workspaceRoot, ".tmp/vrm-production-verification"),
  backend: "both",
  embedded: true,
};
const options = { ...defaults };
const args = process.argv.slice(2);
while (args.length > 0) {
  const flag = args.shift();
  if (flag === "--standalone") {
    options.embedded = false;
    continue;
  }
  if (!["--exe", "--model", "--output", "--backend"].includes(flag)) {
    throw new Error(`unsupported argument: ${flag}`);
  }
  const value = args.shift();
  if (value === undefined) throw new Error(`${flag} requires a value`);
  options[flag.slice(2)] = value;
}
if (!["cpu", "gpu", "both"].includes(options.backend)) {
  throw new Error("--backend must be cpu, gpu, or both");
}
mkdirSync(options.output, { recursive: true });
const prefix = options.embedded ? ["--vrm3d-renderer"] : [];
const backends =
  options.backend === "both" ? ["cpu", "gpu"] : [options.backend];
const fixedActions = [
  "vrm3d.idle",
  "vrm3d.wave",
  "vrm3d.nod",
  "vrm3d.think",
  "vrm3d.reply",
];

function jsonLines(stdout) {
  return stdout
    .split(/\r?\n/u)
    .filter((line) => line.trim() !== "")
    .map((line) => {
      try {
        return JSON.parse(line);
      } catch {
        throw new Error(`renderer emitted non-JSON stdout: ${line}`);
      }
    });
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

function runRenderer(arguments_, timeout = 120_000) {
  const startedAt = performance.now();
  const result = spawnSync(options.exe, [...prefix, ...arguments_], {
    cwd: workspaceRoot,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    timeout,
    windowsHide: true,
  });
  const elapsedMs = performance.now() - startedAt;
  if (result.error !== undefined) throw result.error;
  const events = jsonLines(result.stdout);
  if (result.status !== 0) {
    throw new Error(
      `renderer failed (${result.status}): ${result.stderr}\n${result.stdout}`,
    );
  }
  return { elapsedMs, events, stderr: result.stderr };
}

function verifyAdapter(backend, ready) {
  assert(ready?.event === "ready" && ready.ok === true, `${backend}: no ready`);
  const runtime = ready.runtime;
  const adapter = runtime?.selected_adapter;
  assert(runtime?.requested_mode === backend, `${backend}: mode mismatch`);
  assert(adapter?.backend === "Dx12", `${backend}: DX12 is required`);
  if (backend === "cpu") {
    assert(adapter?.device_type === "Cpu", "CPU mode did not select WARP/CPU");
  } else {
    assert(adapter?.device_type !== "Cpu", "GPU mode selected a CPU adapter");
  }
  assert(
    ready.first_frame?.nontransparent_pixels > 0 &&
      ready.first_frame?.transparent_pixels > 0,
    `${backend}: first frame is blank or opaque`,
  );
  assert(
    ready.transparent_hit_test_verified === true,
    `${backend}: transparent hit-test was not verified`,
  );
  assert(
    ready.model?.control_profile === "vrm3d.standard",
    `${backend}: standard control profile was not verified`,
  );
  assert(
    ["aa", "a"].includes(ready.model?.fixed_mouth_expression),
    `${backend}: fixed mouth expression was not verified`,
  );
  assert(
    ready.model?.supported_extensions?.some((item) =>
      ["VRMC_vrm", "VRM"].includes(item),
    ),
    `${backend}: VRM extension was not reported as supported`,
  );
}

function verifyCapture(file) {
  const bytes = readFileSync(file);
  assert(bytes.length > 1_024, `capture is unexpectedly small: ${file}`);
  assert(
    bytes.subarray(0, 8).equals(
      Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    ),
    `capture is not PNG: ${file}`,
  );
}

function runPose(backend, name, extra = []) {
  const capture = path.join(options.output, `${backend}-${name}.png`);
  const result = runRenderer([
    "host",
    backend,
    options.model,
    "--quality",
    "low",
    "--frames",
    "2",
    "--watchdog-ms",
    "60000",
    "--hidden",
    "--capture",
    capture,
    ...extra,
  ]);
  const ready = result.events.find((event) => event.event === "ready");
  const frames = result.events.filter((event) => event.event === "frame");
  const stopped = result.events.findLast((event) => event.event === "stopped");
  verifyAdapter(backend, ready);
  assert(frames.length >= 1, `${backend}/${name}: no bounded frame event`);
  assert(stopped?.ok === true, `${backend}/${name}: cleanup failed`);
  assert(
    stopped.cleanup?.device_idle === true,
    `${backend}/${name}: device did not reach an idle cleanup point`,
  );
  assert(
    stopped.capture_error === null,
    `${backend}/${name}: capture failed`,
  );
  verifyCapture(capture);
  const report = frames.at(-1)?.report;
  assert(
    typeof report?.checksum_fnv1a64 === "string",
    `${backend}/${name}: missing checksum`,
  );
  return {
    name,
    capture,
    elapsedMs: result.elapsedMs,
    firstFrame: ready.first_frame,
    transparentHitTestVerified: ready.transparent_hit_test_verified,
    adapter: ready.runtime.selected_adapter,
    model: ready.model,
    report,
    cleanup: stopped.cleanup,
  };
}

async function runInteractiveShutdown(backend) {
  return new Promise((resolve, reject) => {
    const startedAt = performance.now();
    const child = spawn(
      options.exe,
      [
        ...prefix,
        "host",
        backend,
        options.model,
        "--quality",
        "low",
        "--watchdog-ms",
        "60000",
        "--hidden",
      ],
      {
        cwd: workspaceRoot,
        windowsHide: true,
        stdio: ["pipe", "pipe", "pipe"],
      },
    );
    let stdout = "";
    let stderr = "";
    let requested = false;
    const timeout = setTimeout(() => {
      child.kill();
      reject(new Error(`${backend}: interactive shutdown timed out`));
    }, 90_000);
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (!requested && stdout.includes('"event":"ready"')) {
        requested = true;
        child.stdin.write('{"command":"shutdown"}\n');
      }
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.once("error", (error) => {
      clearTimeout(timeout);
      reject(error);
    });
    child.once("exit", (code) => {
      clearTimeout(timeout);
      try {
        const events = jsonLines(stdout);
        const ready = events.find((event) => event.event === "ready");
        const stopped = events.findLast((event) => event.event === "stopped");
        verifyAdapter(backend, ready);
        assert(code === 0, `${backend}: shutdown exit ${code}: ${stderr}`);
        assert(
          stopped?.ok === true && stopped.reason === "stdin_shutdown",
          `${backend}: stdin shutdown was not graceful`,
        );
        assert(
          stopped.cleanup?.device_idle === true,
          `${backend}: graceful shutdown did not drain the device queue`,
        );
        resolve({
          elapsedMs: performance.now() - startedAt,
          exitCode: code,
          transparentHitTestVerified: ready.transparent_hit_test_verified,
          cleanup: stopped.cleanup,
        });
      } catch (error) {
        reject(error);
      }
    });
  });
}

async function runForcedTermination(backend) {
  return new Promise((resolve, reject) => {
    const child = spawn(
      options.exe,
      [
        ...prefix,
        "host",
        backend,
        options.model,
        "--quality",
        "low",
        "--watchdog-ms",
        "60000",
        "--hidden",
      ],
      {
        cwd: workspaceRoot,
        windowsHide: true,
        stdio: ["pipe", "pipe", "pipe"],
      },
    );
    let stdout = "";
    let readyAt = 0;
    let killAt = 0;
    const timeout = setTimeout(() => {
      child.kill();
      reject(new Error(`${backend}: forced termination timed out`));
    }, 90_000);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (killAt === 0 && stdout.includes('"event":"ready"')) {
        readyAt = performance.now();
        killAt = readyAt;
        child.kill();
      }
    });
    child.once("error", (error) => {
      clearTimeout(timeout);
      reject(error);
    });
    child.once("exit", (code, signal) => {
      clearTimeout(timeout);
      try {
        const events = jsonLines(stdout);
        verifyAdapter(
          backend,
          events.find((event) => event.event === "ready"),
        );
        assert(killAt !== 0, `${backend}: process exited before ready`);
        assert(
          !events.some((event) => event.event === "stopped"),
          `${backend}: force path unexpectedly ran graceful cleanup`,
        );
        resolve({
          exitCode: code,
          signal,
          terminateToExitMs: performance.now() - killAt,
        });
      } catch (error) {
        reject(error);
      }
    });
  });
}

const report = {
  schemaVersion: 1,
  executable: path.resolve(options.exe),
  model: path.resolve(options.model),
  generatedAt: new Date().toISOString(),
  backends: {},
};
for (const backend of backends) {
  const baseline = runPose(backend, "baseline");
  const actions = fixedActions.map((action) =>
    runPose(backend, action.split(".").at(-1), [
      "--self-test-action",
      action,
    ]),
  );
  const mouthOpen = runPose(backend, "mouth-open", [
    "--self-test-mouth-open",
    "true",
  ]);
  for (const action of actions) {
    assert(
      action.report.checksum_fnv1a64 !==
        baseline.report.checksum_fnv1a64,
      `${backend}/${action.name}: action did not change rendered pixels`,
    );
  }
  assert(
    new Set(actions.map((action) => action.report.checksum_fnv1a64)).size ===
      actions.length,
    `${backend}: fixed actions did not produce five distinct poses`,
  );
  assert(
    mouthOpen.report.checksum_fnv1a64 !==
      baseline.report.checksum_fnv1a64,
    `${backend}: mouth open did not change rendered pixels`,
  );
  report.backends[backend] = {
    baseline,
    actions,
    mouthOpen,
    gracefulShutdown: await runInteractiveShutdown(backend),
    forcedTermination: await runForcedTermination(backend),
  };
}
const reportPath = path.join(options.output, "report.json");
writeFileSync(reportPath, `${JSON.stringify(report, null, 2)}\n`, "utf8");
statSync(reportPath);
console.log(reportPath);
