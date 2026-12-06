from pathlib import Path
import subprocess


UI = Path(__file__).resolve().parents[2] / "core/beichen_hub/native_ui/debug-controls.js"

HARNESS = r"""
const assert = require('node:assert/strict');
const events = new Map(), timers = new Map(), calls = [];
let nextTimer = 0, elements = new Map();
const listen = prefix => ({
  addEventListener(name, callback) {
    const key = prefix + name;
    if (!events.has(key)) events.set(key, new Set());
    events.get(key).add(callback);
  },
  removeEventListener(name, callback) { events.get(prefix + name)?.delete(callback); },
});
const window = listen('');
const document = {...listen('document:'), hidden: false};
const emit = name => { for (const callback of [...(events.get(name) || [])]) callback(); };
const section = {attributes: {}, setAttribute(key, value) { this.attributes[key] = value; }};
const app = {querySelector(selector) {return elements.get(selector) || null;}};
Object.defineProperty(app, 'innerHTML', {set(value) {
  elements = new Map([
    ['#xingshiDebugEnabled', {checked: false, disabled: true, closest: () => section}],
    ['#xingshiDebugStatus', {textContent: '正在读取', className: 'mini'}],
    ['[data-refresh-now]', {disabled: false}],
  ]);
  assert.ok(value.includes('class="v3RefreshToolbar"'));
  assert.ok(!value.includes('data-auto-refresh'));
}});
const control = () => app.querySelector('#xingshiDebugEnabled');
const status = () => app.querySelector('#xingshiDebugStatus');
const refresh = () => app.querySelector('[data-refresh-now]');
const setTimeout = (callback, delay) => {
  assert.equal(delay, 5000);
  const id = ++nextTimer; timers.set(id, callback); return id;
};
const clearTimeout = id => timers.delete(id);
const runTimer = async () => {
  assert.equal(timers.size, 1);
  const [id, callback] = timers.entries().next().value;
  timers.delete(id); await callback();
};
const settings = (enabled = false, sync = 'synced', revision = 1) => ({
  revision, xingshi_debug: {details_enabled: enabled}, effective: {host_sync: sync},
});
let response = () => settings();
const api = async (url, options = {}) => {
  assert.equal(url, '/api/debug/settings');
  assert.ok(!options.method || options.method === 'POST');
  calls.push({url, ...options});
  return response(options, calls.length);
};
const deferred = () => {
  let resolve; const promise = new Promise(done => {resolve = done;});
  return {promise, resolve};
};
const flush = async () => {for (let i = 0; i < 6; i++) await Promise.resolve();};
"""


def run_node(body: str) -> None:
    result = subprocess.run(
        ["node", "-"],
        input=HARNESS + UI.read_text(encoding="utf-8")
        + "\n(async()=>{\n" + body
        + "\n})().catch(error=>{process.stderr.write(error.stack);process.exitCode=1});\n",
        encoding="utf-8", capture_output=True, timeout=30,
    )
    assert result.returncode == 0, result.stderr


def test_debug_settings_load_waiting_refreshes_passively_until_host_synced() -> None:
    run_node(r"""
response = (_, count) => settings(false, count === 1 ? 'waiting' : 'synced');
await loadDebugControls();
assert.equal(control().checked, false);
assert.match(status().textContent, /等待宿主同步/);
assert.equal(timers.size, 1);
await runTimer();
assert.match(status().textContent, /宿主已同步/);
assert.equal(timers.size, 0);
assert.equal(calls.length, 2);
assert.ok(calls.every(call => !call.method));
assert.equal(section.attributes['aria-busy'], 'false');
emit('pagehide');
""")


def test_debug_settings_save_waiting_then_sync_uses_updated_revision() -> None:
    run_node(r"""
response = (options, count) => options.method === 'POST'
  ? {settings: settings(true, 'waiting', 2)} : settings(count > 1, 'synced', count > 1 ? 2 : 1);
await loadDebugControls();
control().checked = true;
await control().onchange();
assert.deepEqual(JSON.parse(calls[1].body), {
  expected_revision: 1, xingshi_debug: {details_enabled: true},
});
assert.match(status().textContent, /已保存：开启.*等待宿主同步/);
await runTimer();
assert.match(status().textContent, /已保存：开启.*宿主已同步/);
assert.equal(timers.size, 0);
await control().onchange();
assert.equal(JSON.parse(calls[3].body).expected_revision, 2);
emit('pagehide');
assert.equal(timers.size, 0);
""")


def test_debug_settings_hidden_aborts_observation_and_resumes_one_read() -> None:
    run_node(r"""
response = () => settings(false, 'waiting');
await loadDebugControls();
document.hidden = true; emit('document:visibilitychange');
assert.equal(timers.size, 0);
assert.equal(calls.length, 1);
const pending = deferred();
response = () => pending.promise;
document.hidden = false; emit('document:visibilitychange');
assert.equal(calls.length, 2);
document.hidden = true; emit('document:visibilitychange');
assert.equal(calls[1].signal.aborted, true);
pending.resolve(settings(true)); await flush();
assert.equal(control().checked, false);
assert.equal(timers.size, 0);
response = () => settings(false);
document.hidden = false; emit('document:visibilitychange'); await flush();
assert.equal(calls.length, 3);
assert.match(status().textContent, /宿主已同步/);
emit('pagehide');
assert.equal(events.get('document:visibilitychange').size, 0);
""")


def test_debug_settings_show_during_aborted_read_retries_without_overlap() -> None:
    run_node(r"""
const pending = deferred();
response = (_, count) => count === 1 ? pending.promise : settings(true);
const loading = loadDebugControls();
document.hidden = true; emit('document:visibilitychange');
document.hidden = false; emit('document:visibilitychange');
assert.equal(calls.length, 1);
pending.resolve(settings(false)); await loading; await flush();
assert.equal(calls.length, 2);
assert.equal(control().checked, true);
assert.equal(control().disabled, false);
emit('pagehide');
""")


def test_debug_settings_reloading_and_pagehide_destroy_old_observation() -> None:
    run_node(r"""
response = () => settings(false, 'waiting');
await loadDebugControls();
await loadDebugControls();
assert.equal(timers.size, 1);
assert.equal(events.get('pagehide').size, 1);
assert.equal(events.get('document:visibilitychange').size, 1);
const pending = deferred(); response = () => pending.promise;
const reading = runTimer();
const oldStatus = status(), oldText = oldStatus.textContent;
emit('pagehide');
assert.equal(calls.at(-1).signal.aborted, true);
pending.resolve(settings(true)); await reading;
assert.equal(oldStatus.textContent, oldText);
assert.equal(timers.size, 0);
assert.equal(events.get('pagehide').size, 0);
assert.equal(events.get('document:visibilitychange').size, 0);
""")


def test_debug_settings_destroyed_view_does_not_apply_late_save() -> None:
    run_node(r"""
await loadDebugControls();
const pending = deferred(); response = () => pending.promise;
control().checked = true;
const saving = control().onchange();
const oldStatus = status();
emit('pagehide');
pending.resolve({settings: settings(true, 'waiting', 2)}); await saving;
assert.equal(oldStatus.textContent, '正在保存');
assert.equal(timers.size, 0);
""")


def test_debug_settings_read_and_save_do_not_overlap() -> None:
    run_node(r"""
response = () => settings(false, 'waiting');
await loadDebugControls();
const saving = deferred(); response = () => saving.promise;
control().checked = true;
const save = control().onchange();
assert.equal(timers.size, 0);
await refresh().onclick(); await control().onchange();
assert.equal(calls.length, 2);
saving.resolve({settings: settings(true, 'waiting', 2)}); await save;
const reading = deferred(); response = () => reading.promise;
const read = runTimer();
assert.equal(control().disabled, true);
await refresh().onclick(); await control().onchange();
assert.equal(calls.length, 3);
assert.equal(calls.filter(call => call.method === 'POST').length, 1);
reading.resolve(settings(true, 'synced', 2)); await read;
assert.equal(timers.size, 0);
emit('pagehide');
""")


def test_debug_settings_read_and_save_failures_keep_manual_retry_available() -> None:
    run_node(r"""
response = () => {throw new Error('offline');};
await loadDebugControls();
assert.match(status().textContent, /读取失败/);
assert.equal(control().disabled, true);
assert.equal(refresh().disabled, false);
response = () => settings(false);
await refresh().onclick();
assert.equal(control().disabled, false);
control().checked = true;
response = () => {throw new Error('revision conflict');};
await control().onchange();
assert.equal(control().checked, false);
assert.match(status().textContent, /未保存，请刷新后重试/);
assert.equal(refresh().disabled, false);
assert.equal(timers.size, 0);
emit('pagehide');
""")
