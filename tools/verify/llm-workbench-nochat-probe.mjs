import { spawn } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { mkdir, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import readline from 'node:readline';

const bundleRoot = process.argv[2];
if (!bundleRoot) throw new Error('Usage: node llm-workbench-nochat-probe.mjs <sealed-bundle-root>');
const bundle = path.resolve(bundleRoot);
const executable = path.join(bundle, 'runtime', 'llm-workbench-sidecar', 'llm-workbench-sidecar.exe');
const resourceRoot = path.join(path.dirname(executable), '_internal');
if (!(await stat(executable)).isFile() || !(await stat(resourceRoot)).isDirectory()) {
  throw new Error('The sealed bundle sidecar executable or resource root is unavailable.');
}
const evidenceRoot = path.resolve('var', 'verify', `llm-workbench-nochat-probe-${randomUUID()}`);
await mkdir(evidenceRoot, { recursive: false });
const dataRoot = path.join(evidenceRoot, 'data');
await mkdir(dataRoot, { recursive: false });
const reportPath = path.join(evidenceRoot, 'report.json');
const report = {
  schema_version: 1,
  bundle_root: bundle,
  executable,
  resource_root: resourceRoot,
  data_root: dataRoot,
  observations: [],
  stdout: { complete: false, lines: 0, bytes: 0 },
  stderr: { complete: false, bytes: 0 },
  shutdown_sent: false,
  stdin_eof_sent: false,
  exit_code: null,
  exit_signal: null,
  status: 'running',
};
const persist = () => writeFile(reportPath, `${JSON.stringify(report, null, 2)}\n`, { flag: 'w' });
const label = (value) => typeof value === 'string' && /^[a-zA-Z0-9_.:-]{1,160}$/.test(value)
  ? value : '<missing-or-invalid>';
const requireContract = (condition, code) => {
  if (!condition) throw new Error(code);
};
const token = randomBytes(32).toString('hex');
const child = spawn(executable, ['--staged-stdio', '--data-root', dataRoot, '--resource-root', resourceRoot], {
  cwd: path.dirname(executable),
  env: { ...process.env, YICHEN_LLM_WORKBENCH_SESSION_TOKEN: token },
  stdio: ['pipe', 'pipe', 'pipe'],
  windowsHide: true,
});
report.pid = child.pid ?? null;
let pending = null;
let streamFailure = null;
child.stdout.on('data', (chunk) => { report.stdout.bytes += chunk.length; });
child.stdout.on('end', () => { report.stdout.complete = true; });
child.stderr.on('data', (chunk) => { report.stderr.bytes += chunk.length; });
child.stderr.on('end', () => { report.stderr.complete = true; });
child.on('error', () => {
  streamFailure = new Error('sidecar_process_error');
  pending?.reject(streamFailure);
});
child.stdin.on('error', () => {
  streamFailure = new Error('sidecar_stdin_error');
  pending?.reject(streamFailure);
});
const closed = new Promise((resolve) => child.once('close', (code, signal) => {
  report.exit_code = code;
  report.exit_signal = signal;
  pending?.reject(new Error('sidecar_closed_before_response'));
  resolve();
}));
const lines = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
lines.on('line', (line) => {
  report.stdout.lines += 1;
  if (!pending) {
    streamFailure = new Error('unexpected_unsolicited_frame');
    return;
  }
  try {
    pending.resolve(JSON.parse(line));
  } catch {
    pending.reject(new Error('sidecar_frame_json_invalid'));
  }
});
const send = (frame) => child.stdin.write(`${JSON.stringify(frame)}\n`);
const receive = (timeoutMs, write) => new Promise((resolve, reject) => {
  if (streamFailure) return reject(streamFailure);
  const timer = setTimeout(() => reject(new Error('sidecar_response_timeout')), timeoutMs);
  pending = {
    resolve: (frame) => { clearTimeout(timer); pending = null; resolve(frame); },
    reject: (error) => { clearTimeout(timer); pending = null; reject(error); },
  };
  write();
});
let sequence = 0;
async function invoke(operation, payload, timeoutMs = 8000) {
  const requestId = `nochat-probe-${++sequence}`;
  const frame = await receive(timeoutMs, () => send({
    type: 'request', protocol_version: 3, request_id: requestId, operation,
    trace: { trace_id: '1'.repeat(32), span_id: '2'.repeat(16) },
    payload, max_output_bytes: 1048576,
  }));
  const observation = {
    operation,
    request_id: frame.request_id === requestId ? requestId : '<mismatched-or-missing>',
    type: label(frame.type),
    code: frame.code === undefined ? null : label(frame.code),
  };
  report.observations.push(observation);
  requireContract(frame.request_id === requestId && frame.protocol_version === 3, 'response_correlation_invalid');
  requireContract(frame.type === 'result' || frame.type === 'failure', 'response_terminal_type_invalid');
  return [frame, observation];
}
function requireFailure(frame, code) {
  requireContract(frame.type === 'failure' && frame.code === code, 'unexpected_operation_response');
}
try {
  await persist();
  const hello = await receive(8000, () => send({ type: 'hello', protocol_version: 3, session_token: token }));
  report.handshake = { type: label(hello.type), protocol_version: hello.protocol_version === 3 ? 3 : null };
  requireContract(hello.type === 'hello_accepted' && hello.protocol_version === 3, 'handshake_invalid');
  const deadline = Date.now() + 180000;
  let ready;
  while (Date.now() < deadline) {
    const [health, observation] = await invoke('system.health', {});
    const payload = health.payload;
    observation.health = {
      protocol: label(payload?.protocol), status: label(payload?.status),
      chat: payload?.chat === undefined ? null : {
        status: label(payload?.chat?.status), diagnostic_code: label(payload?.chat?.diagnostic_code),
      },
      ocr: payload?.ocr === undefined ? null : {
        status: label(payload?.ocr?.status),
        registered_models: Number.isInteger(payload?.ocr?.registered_models) ? payload.ocr.registered_models : null,
        task_count: Number.isInteger(payload?.ocr?.task_count) ? payload.ocr.task_count : null,
        active_tasks: Number.isInteger(payload?.ocr?.active_tasks) ? payload.ocr.active_tasks : null,
      },
    };
    requireContract(health.type === 'result' && payload?.protocol === 'yichen.llm-workbench-sidecar.v2'
      && ['starting', 'ready'].includes(payload?.status), 'runtime_health_invalid');
    if (payload.status === 'ready') { ready = payload; break; }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  requireContract(ready !== undefined, 'runtime_ready_deadline_expired');
  requireContract(ready.chat?.status === 'unconfigured'
    && ready.chat?.diagnostic_code === 'llm.workbench.chat_unconfigured'
    && Object.keys(ready.chat).length === 2, 'runtime_not_exact_nochat');
  requireContract(ready.ocr?.status === 'healthy' && ready.ocr?.registered_models === 2
    && Number.isInteger(ready.ocr?.task_count) && ready.ocr.task_count === 0
    && Number.isInteger(ready.ocr?.active_tasks) && ready.ocr.active_tasks === 0, 'ocr_health_invalid');

  const [snapshot] = await invoke('llm.control.snapshot', {
    schema_version: '2.0', operation: 'llm.control.snapshot',
  });
  requireContract(snapshot.type === 'result' && snapshot.payload?.operation === 'llm.control.snapshot.result',
    'control_snapshot_invalid');
  const [taskInjection] = await invoke('llm.task.list', {
    schema_version: '2.0', operation: 'llm.task.list', caller_grant: { authenticated: true },
  });
  requireFailure(taskInjection, 'llm.workbench.runtime_not_started');
  const [controlInjection] = await invoke('llm.control.snapshot', {
    schema_version: '2.0', operation: 'llm.control.snapshot', caller_grant: { authenticated: true },
  });
  requireFailure(controlInjection, 'llm.workbench.request_invalid');
  const [submit, submitObservation] = await invoke('llm.task.submit', {
    schema_version: '2.0', operation: 'llm.task.submit', caller_idempotency_key: 'package-submit-cancel',
    task_port_ref: 'port:llm-workbench-sidecar-v2',
    goal: 'Accept this package smoke task and then honor cancellation.',
    acceptance_contract: {
      summary: 'The task lifecycle closes through the standard port.',
      criteria: ['A terminal report can be acknowledged.'],
    },
  });
  submitObservation.admitted_present = Object.hasOwn(submit, 'admitted') || Object.hasOwn(submit.payload ?? {}, 'admitted');
  submitObservation.execution_ref_present = Object.hasOwn(submit, 'execution_ref')
    || Object.hasOwn(submit.payload ?? {}, 'execution_ref');
  requireFailure(submit, 'llm.workbench.chat_unconfigured');
  requireContract(!submitObservation.admitted_present && !submitObservation.execution_ref_present, 'submit_adoption_unexpected');
  requireContract(!streamFailure, 'unexpected_stdio_frame');
  send({ type: 'shutdown', protocol_version: 3 });
  report.shutdown_sent = true;
  child.stdin.end();
  report.stdin_eof_sent = true;
  let exitTimer;
  try {
    await Promise.race([closed, new Promise((_, reject) => {
      exitTimer = setTimeout(() => reject(new Error('sidecar_natural_exit_timeout')), 60000);
    })]);
  } finally { clearTimeout(exitTimer); }
  requireContract(report.exit_code === 0 && report.exit_signal === null && report.stdout.complete
    && report.stderr.complete && report.stderr.bytes === 0 && !streamFailure, 'sidecar_exit_or_streams_invalid');
  report.status = 'passed';
  report.task_lifecycle = 'unavailable_chat_unconfigured';
} catch (error) {
  report.status = 'unknown';
  report.failure = label(error.message);
  process.exitCode = 1;
  // Do not kill or close an unknown live runtime; retain its isolated evidence root.
} finally {
  await persist();
  console.log(JSON.stringify({ status: report.status, report_path: reportPath, pid: report.pid, failure: report.failure ?? null }));
}
