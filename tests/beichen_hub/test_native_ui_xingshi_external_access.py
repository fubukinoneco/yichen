from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[2]
UI = ROOT / "core" / "beichen_hub" / "native_ui"
HOST = ROOT / "apps" / "yichen-desktop" / "src-tauri" / "src"


def _run(script: str, *, chunks: bool = False) -> None:
    tables = (UI / "formal-tables.js").read_text(encoding="utf-8")
    source = (UI / "xingshi-external-access.js").read_text(encoding="utf-8")
    bridges = (UI / "bridges.js").read_text(encoding="utf-8")
    wrapper = bridges.split("const XINGSHI_EXTERNAL_DATA_ACTIONS", 1)[1].split(
        "const XINGSHI_ORGANIZER_SCHEDULE_STATUS_VERSION", 1
    )[0]
    setup = """
const assert = require('node:assert/strict');
const listeners = new Map(), timers = new Map();
let sequence = 0, observations = 0, dataCalls = 0, data = async () => ({ok:true});
let snapshot = {schema_version:1, state:'available', reason:null, observed_at_unix_ms:100,
  person_id:'person-a', personal_workspace_id:'workspace-a', runtime_generation:1, lifecycle_token:'initial'};
let observationError = null;
const document = {hidden:false, body:{}, addEventListener(name, callback) { listeners.set(name, callback); }};
const window = {addEventListener(name, callback) { listeners.set(name, callback); },
  dispatchEvent(event) { listeners.get(event.type)?.(event); }};
const location = {pathname:'/xingshi/data'};
const v3View = 'xingshi-memory-events';
let xingshiFormalDisplayScope = {person_id:'person-a', personal_workspace_id:'workspace-a', identity_epoch:1, worker_generation:1};
const setTimeout = callback => { const id = ++sequence; timers.set(id, callback); return id; };
const clearTimeout = id => timers.delete(id);
const xingshiFormalHostError = code => { const error = new Error(code); error.code = code; return error; };
const xingshiFormalHostRequestRaw = async (action, payload) => {
  if (action === 'external_access_status') { observations++; if (observationError) throw observationError; return {...snapshot}; }
  dataCalls++; return data(action, payload);
};
"""
    payload = setup + source + "\nconst XINGSHI_EXTERNAL_DATA_ACTIONS" + wrapper
    if chunks:
        payload += "\n" + tables
    result = subprocess.run(
        ["node", "-"], input=payload + "\n" + script, text=True, capture_output=True,
        encoding="utf-8", cwd=ROOT, check=False,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_external_data_gate_fails_closed_but_leaves_status_and_cancel_usable() -> None:
    _run("""
(async () => {
  snapshot.state = 'locked';
  for (const action of ['business_query','business_get','business_save','memory_maintenance_target',
    'memory_maintain','migration_export','migration_import','migration_confirm','migration_save'])
    await assert.rejects(xingshiFormalHostRequest(action), /external_access_locked/);
  await assert.rejects(xingshiFormalHostRequest('run_once', {task_kind:'monthly_backup'}), /external_access_locked/);
  assert.equal(dataCalls, 0);
  for (const action of ['health','manual_status','migration_status','cancel','graph_read'])
    await xingshiFormalHostRequest(action);
  assert.equal(dataCalls, 5);
  snapshot.state = 'unknown'; snapshot.lifecycle_token = null;
  await assert.rejects(xingshiFormalHostRequest('business_query'), /external_access_unknown/);
  observationError = new Error('temporary observation unavailable');
  await assert.rejects(xingshiFormalHostRequest('business_get'), /temporary observation/);
  assert.equal(dataCalls, 5);
  observationError = null; snapshot.state = 'available'; snapshot.lifecycle_token = 'after-end';
  await xingshiFormalHostRequest('business_query');
  assert.equal(dataCalls, 6);
  snapshot.person_id = 'other-owner';
  await assert.rejects(xingshiFormalHostRequest('business_query'), /external_access_unknown/);
  assert.equal(dataCalls, 6);
  listeners.get('pagehide')();
})().catch(error => { console.error(error); process.exitCode = 1; });
""")


def test_access_changes_discard_inflight_and_stop_chunks_and_hidden_requests() -> None:
    _run("""
(async () => {
  let resolveData, entered;
  const started = new Promise(resolve => { entered = resolve; });
  data = () => new Promise(resolve => { resolveData = resolve; entered(); });
  const inflight = xingshiFormalHostRequest('business_query');
  await started;
  snapshot.lifecycle_token = 'a-new-run-started-and-already-ended';
  await xingshiExternalAccess.observe();
  resolveData({records:['obsolete']});
  await assert.rejects(inflight, /external_access_changed/);

  let chunks = 0;
  data = async (action, payload) => {
    chunks++;
    snapshot.state = 'locked';
    await xingshiExternalAccess.observe();
    return {dataset:payload.dataset, record_id:payload.record_id, modified_at:payload.modified_at,
      chunk_text:'{"content":', next_offset:11};
  };
  await assert.rejects(readXingshiBusinessRecord('event_records','record-a','time-a'), /external_access_changed/);
  assert.equal(chunks, 1);
  document.hidden = true; listeners.get('visibilitychange')();
  const before = dataCalls;
  await assert.rejects(xingshiFormalHostRequest('business_query'), /external_access_unknown/);
  assert.equal(dataCalls, before);
  assert.equal(timers.size, 0);
  document.hidden = false; snapshot.state = 'available'; snapshot.lifecycle_token = 'complete';
  listeners.get('visibilitychange')();
  await xingshiExternalAccess.ensure();
  assert.equal(xingshiExternalAccess.available(), true);
  const lease = xingshiExternalAccess.epoch();
  snapshot.runtime_generation++;
  await xingshiExternalAccess.observe();
  assert.throws(() => xingshiExternalAccess.assertCurrent(lease), /external_access_changed/);
  listeners.get('pagehide')();
})().catch(error => { console.error(error); process.exitCode = 1; });
""", chunks=True)


def test_ui_lock_does_not_touch_unsaved_values_or_reload_drafts() -> None:
    _run("""
(async () => {
  const draft = {disabled:false, title:'original', value:'unsaved content', isConnected:true};
  const alreadyDisabled = {disabled:true, title:'busy', value:'other input', isConnected:true};
  let notice = null, refreshes = 0, dirty = true;
  global.app = {querySelectorAll:() => [draft, alreadyDisabled], querySelector:selector =>
    selector === '[data-xingshi-access-state]' ? notice : {prepend:node => { notice = node; }}};
  document.querySelectorAll = () => [];
  document.createElement = () => ({dataset:{}, textContent:'', setAttribute(){}, remove(){ notice = null; }});
  await xingshiExternalAccess.ensure();
  xingshiExternalAccess.bindView(() => { if (!dirty) refreshes++; });
  snapshot.state = 'locked';
  await xingshiExternalAccess.observe();
  assert.equal(draft.disabled, true);
  assert.equal(draft.value, 'unsaved content');
  snapshot.state = 'available'; snapshot.lifecycle_token = 'finished';
  await xingshiExternalAccess.observe();
  await Promise.resolve(); await Promise.resolve();
  assert.equal(draft.disabled, false);
  assert.equal(draft.title, 'original');
  assert.equal(alreadyDisabled.disabled, true);
  assert.equal(draft.value, 'unsaved content');
  assert.equal(refreshes, 0);
  listeners.get('pagehide')();
})().catch(error => { console.error(error); process.exitCode = 1; });
""")


def test_late_obsolete_read_does_not_invalidate_recovered_access() -> None:
    _run("""
(async () => {
  let finish, entered;
  const started = new Promise(resolve => { entered = resolve; });
  data = () => new Promise(resolve => { finish = resolve; entered(); });
  const oldRead = xingshiFormalHostRequest('business_query');
  await started;
  snapshot.lifecycle_token = 'new-confirmed-lifecycle';
  await xingshiExternalAccess.observe();
  const recoveredEpoch = xingshiExternalAccess.epoch();
  finish({records:['obsolete']});
  await assert.rejects(oldRead, /external_access_changed/);
  assert.equal(xingshiExternalAccess.available(), true);
  assert.equal(xingshiExternalAccess.epoch(), recoveredEpoch);
  xingshiExternalAccess.assertCurrent(recoveredEpoch);
  listeners.get('pagehide')();
})().catch(error => { console.error(error); process.exitCode = 1; });
""")


def test_host_admission_is_external_only_and_observation_has_bounded_metadata() -> None:
    formal = (HOST / "xingshi_formal.rs").read_text(encoding="utf-8")
    for command in (
        "business_query", "business_save", "business_get", "prompt_read", "notebook_read",
        "notebook_save", "memory_maintenance_target", "memory_maintain",
    ):
        body = formal.split(f"pub(crate) fn xingshi_formal_{command}(", 1)[1].split(
            "#[tauri::command]", 1
        )[0]
        assert "external_access::require(" in body, command
        assert "access.recheck(&app)?;" in body, command
    helper = (HOST / "xingshi_external_access.rs").read_text(encoding="utf-8")
    observation = helper.split("fn observe_metadata(", 1)[1].split("fn lifecycle_active(", 1)[0]
    for forbidden in ("xingshi_formal()", "manual_status", "activate_person", "sha256", "checkpoint", "result_json"):
        assert forbidden not in observation
    for required in ("read_only(true)", "try_lock()", "1000ms", "HISTORY_WATERMARK_SQL", "ACTIVE_METADATA_SQL"):
        assert required in observation
    watermark = helper.split("const HISTORY_WATERMARK_SQL", 1)[1].split("const ACTIVE_METADATA_SQL", 1)[0]
    assert "sum(queue.revision)" in watermark
    assert "record_json" not in watermark
    assert "DISTINCT ON" not in helper
    assert "LIMIT 65" in helper
    assert "external_access::" not in (HOST / "beichen.rs").read_text(encoding="utf-8")
    sync = formal.split("pub(crate) fn sync_formal_memory_before_conversation(", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert "external_access::" not in sync
    assert '"xingshi-external-access.js"' in (ROOT / "core/beichen_hub/native_frontend.py").read_text(encoding="utf-8")


def test_host_mutation_readbacks_recheck_before_their_own_wake() -> None:
    formal = (HOST / "xingshi_formal.rs").read_text(encoding="utf-8")
    for command, mutation in (
        ("notebook_save", '"settings.notebook.save"'),
        ("memory_maintain", ".maintain_formal_memory(&maintenance, &reauth)"),
    ):
        body = formal.split(f"pub(crate) fn xingshi_formal_{command}(", 1)[1].split(
            "#[tauri::command]", 1
        )[0]
        mutation_at = body.index(mutation)
        assert body.count("access.recheck(&app)") == 2, command
        assert body.index("access.recheck(&app)?;") < mutation_at, command
        assert body.index("validate_privileged_reauth_authority(") < mutation_at, command
        assert body.count("state.wake();") == 1, command
        final_recheck_at = body.rindex("access.recheck(&app)")
        wake_at = body.index("state.wake();")
        assert mutation_at < final_recheck_at < wake_at, (
            f"{command}: the caller's own wake changes the generation and must not invalidate its readback"
        )
        assert "let readback_access = access.recheck(&app);" in body, command
        assert "?" not in body[final_recheck_at:wake_at], (
            f"{command}: a committed mutation must wake the supervisor even if its readback is stale"
        )
        assert wake_at < body.index("readback_access?;") < body.index(
            "CommandResponseEnvelope::succeeded("
        ), command
