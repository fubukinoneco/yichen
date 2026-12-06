from pathlib import Path
import subprocess

from core.beichen_hub import native_frontend


def test_business_save_dialog_requires_password_without_manual_reason(tmp_path):
    source = Path(native_frontend.__file__).with_name("native_ui").joinpath("formal-tables.js").read_text(encoding="utf-8")
    script = tmp_path / "protected-save.cjs"
    script.write_text(source + r'''
const assert = require('node:assert/strict');
global.escapeHtml = value => String(value);
global.window = new EventTarget();
global.xingshiFormalDisplayScope = {identity_epoch:1};
let actorHint = {schema_version:1,actor_person_id:'PID_current_core',reauth_available:true};
let hintReads = 0;
global.beichenGovernanceHostRequest = async (action,payload) => {
  assert.equal(action,'tool_approval_settings');
  assert.deepEqual(payload,{});
  hintReads++;
  return {protected_actor_hint:actorHint};
};
const settle=()=>new Promise(resolve=>setImmediate(resolve));
let host;
global.document = {
  body: {append(value) { host = value; }},
  createElement() {
    const elements = {};
    const dialog = {querySelector(selector) {
      return elements[selector] ??= {value: '', disabled:selector==='[data-save-confirm]', focus() {this.focused = true;}};
    }, showModal() {}, close() {this.closed = true;}};
    return {innerHTML:'', firstElementChild:dialog, remove(){this.removed = true;}};
  },
};
(async () => {
  const pending = requestProtectedSave('保存人物记录', {includeReason:false});
  await settle();
  assert(!host.innerHTML.includes('data-save-reason'));
  const dialog = host.firstElementChild;
  assert(dialog.querySelector('[data-save-password]').focused);
  assert.equal(dialog.querySelector('[data-save-actor-hint]').textContent,'PID_current_core');
  dialog.querySelector('[data-save-confirm]').onclick();
  assert.equal(dialog.closed, undefined);
  assert.equal(dialog.querySelector('[data-save-state]').textContent, '请填写密码。');
  dialog.querySelector('[data-save-password]').value = 'fixture-only-password';
  dialog.querySelector('[data-save-confirm]').onclick();
  assert.deepEqual(await pending, {reason:'用户在星识云图界面保存人物记录', password:'fixture-only-password'});
  assert.equal(dialog.querySelector('[data-save-password]').value, '');
  assert(host.removed);
  const old = requestProtectedSave('维护正式记忆');
  await settle();
  assert(host.innerHTML.includes('data-save-reason'));
  host.firstElementChild.querySelector('[data-save-password]').value = 'fixture';
  host.firstElementChild.querySelector('[data-save-confirm]').onclick();
  assert.equal(host.firstElementChild.closed, undefined);
  host.firstElementChild.querySelector('[data-save-cancel]').onclick();
  await assert.rejects(old, /save_cancelled/);
  const actor = requestProtectedSave('维护正式记忆',{includeReason:false,includeActor:true});
  await settle();
  assert(host.innerHTML.includes('data-save-actor autocomplete="off" readonly'));
  assert.equal(host.firstElementChild.querySelector('[data-save-actor]').value,'PID_current_core');
  host.firstElementChild.querySelector('[data-save-password]').value='fresh-password';
  host.firstElementChild.querySelector('[data-save-confirm]').onclick();
  assert.equal((await actor).actorPersonId,'PID_current_core');
  actorHint = {schema_version:1,actor_person_id:null,reauth_available:false};
  const unavailable=requestProtectedSave('Unavailable',{includeReason:false});
  await settle();
  assert.equal(host.firstElementChild.querySelector('[data-save-confirm]').disabled,true);
  assert(host.firstElementChild.querySelector('[data-save-state]').textContent.includes('不能准备超限验证'));
  host.firstElementChild.querySelector('[data-save-password]').value='must-not-be-sent';
  host.firstElementChild.querySelector('[data-save-confirm]').onclick();
  assert.equal(host.firstElementChild.closed,undefined);
  host.firstElementChild.querySelector('[data-save-cancel]').onclick();
  await assert.rejects(unavailable,/save_cancelled/);
  actorHint = {schema_version:1,actor_person_id:'PID_new_core',reauth_available:true};
  const frozen=requestProtectedSave('Frozen candidate',{includeActor:true,initialActorPersonId:'PID_previous_core'});
  await settle();
  assert.equal(host.firstElementChild.querySelector('[data-save-confirm]').disabled,true);
  assert(host.firstElementChild.querySelector('[data-save-state]').textContent.includes('候选中的核心管理员身份'));
  host.firstElementChild.querySelector('[data-save-cancel]').onclick();
  await assert.rejects(frozen,/save_cancelled/);
  const scoped=requestProtectedSave('Scoped');
  await settle();
  global.xingshiFormalDisplayScope={identity_epoch:2};
  window.dispatchEvent(new Event('xingshi-formal-display-scope'));
  await assert.rejects(scoped,/save_cancelled/);
  assert(host.removed);
  assert.equal(hintReads,6);
})().catch(error => {console.error(error);process.exitCode=1;});
''', encoding="utf-8")
    result = subprocess.run(["node", str(script)], capture_output=True, text=True)
    assert result.returncode == 0, result.stderr
    assert 'requestProtectedSave("保存主动笔记", { includeReason: false })' in source
    assert 'requestProtectedSave(`${XINGSHI_MUTATION_LABELS[action]}${definition.title}`' in source
    assert 'password: authorization.password, mutation' in source
    assert 'actor_person_id: authorization.actorPersonId' not in source
